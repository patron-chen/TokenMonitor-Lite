mod antigravity;
mod codex;
mod dsh;
mod provider;
mod timing;

use std::{collections::HashSet, fs::File, io::{self, BufRead, BufReader, Read}, path::Path};

use chrono::DateTime;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{model::{Session, Span, TokenCounts, PAGE_SIZE}, sources::Sources};
pub(crate) use codex::context_effort as codex_context_effort;
pub(crate) use provider::{enrich_sessions, prepare_sessions, SessionIndex};
use timing::{Performance, TranscriptTiming};

const MAX_LINE: usize = 16 * 1024 * 1024;

#[derive(Clone, Copy, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum Sort
{
    #[default]
    Newest,
    Tokens,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Detail
{
    pub session: Session,
    pub exchanges: Vec<Exchange>,
    pub total: usize,
    pub status: &'static str,
    pub observed_tokens: u64,
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Exchange
{
    id: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    member_id: Option<String>,
    background_review: bool,
    prompt: Option<String>,
    prompt_at: Option<i64>,
    last_used_at: Option<i64>,
    tokens: u64,
    turns: Vec<Turn>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Turn
{
    at: Option<i64>,
    model: Option<String>,
    tools: Vec<String>,
    counts: TokenCounts,
    tokens: u64,
    kind: &'static str,
    reasoning_effort: Option<String>,
    performance: Option<Performance>,
    #[serde(skip)]
    timing: Option<TranscriptTiming>,
    #[serde(skip)]
    response_id: Option<String>,
    #[serde(skip)]
    service_tier: Option<String>,
    #[serde(skip)]
    reasoning_exposed: bool,
}

impl Turn
{
    fn new(
        at: Option<i64>, model: Option<String>, tools: Vec<String>, counts: TokenCounts, kind: &'static str,
        reasoning_effort: Option<String>,
    ) -> Self
    {
        Self {
            at, model, tools, counts, tokens: counts.total(), kind, reasoning_effort,
            performance: None, timing: None, response_id: None, service_tier: None, reasoning_exposed: false,
        }
    }

    fn with_timing(mut self, timing: Option<TranscriptTiming>) -> Self
    {
        self.timing = timing;
        self
    }
}

#[derive(Default)]
struct Conversation
{
    exchanges: Vec<Exchange>,
    active: Option<usize>,
    pending: Exchange,
    native_id: Option<String>,
    metering: Option<MeteredFile>,
}

pub(crate) struct MeteredRequest
{
    pub at: i64,
    pub model: Option<String>,
    pub service_tier: Option<String>,
    pub id: Option<String>,
    pub counts: TokenCounts,
}

#[derive(Default)]
pub(crate) struct MeteredFile
{
    pub requests: Vec<MeteredRequest>,
    pub partial: bool,
    pub custom_provider: bool,
    since: i64,
}

/// Use the same de-duplicated turns as session detail, retaining only metering fields.
pub(crate) fn read_metered(
    tool: &str, path: &Path, since: i64, observe_quota: impl FnMut(&Value),
) -> io::Result<MeteredFile>
{
    let span = Span { zone: chrono_tz::UTC, start: None, end: None };
    let mut conversation = Conversation {
        metering: Some(MeteredFile { since, ..MeteredFile::default() }), ..Conversation::default()
    };
    let partial = if tool == "codex"
    {
        codex::read_observing(path, &span, &mut conversation, observe_quota)?
    }
    else
    {
        antigravity::read(&[path.to_owned()], &[], &span, &mut conversation)?
    };
    let mut file = conversation.metering.unwrap();
    file.partial |= partial;
    Ok(file)
}

impl Conversation
{
    fn prompt(&mut self, text: String, at: Option<i64>)
    {
        self.begin(Exchange { prompt: Some(text), prompt_at: at, ..Exchange::default() });
    }

    fn begin(&mut self, exchange: Exchange)
    {
        if self.metering.is_some() { return; }
        self.active = None;
        self.pending = exchange;
    }

    fn add(&mut self, span: &Span, turn: Turn, standalone: bool)
    {
        if !span.contains(turn.at) || turn.tokens == 0 { return; }
        if let Some(meter) = &mut self.metering
        {
            let Some(at) = turn.at else { meter.partial = true; return };
            if at >= meter.since
            {
                meter.requests.push(MeteredRequest {
                    at, model: turn.model, service_tier: turn.service_tier, id: turn.response_id, counts: turn.counts,
                });
            }
            return;
        }
        if standalone || self.active.is_none()
        {
            let mut group = if standalone { Exchange::default() } else { std::mem::take(&mut self.pending) };
            group.id = self.exchanges.len();
            if !standalone { self.active = Some(group.id); }
            group.add(turn);
            self.exchanges.push(group);
            return;
        }
        self.exchanges[self.active.expect("active exchange")].add(turn);
    }
}

impl Exchange
{
    fn add(&mut self, turn: Turn)
    {
        self.last_used_at = self.last_used_at.max(turn.at);
        self.tokens += turn.tokens;
        self.turns.push(turn);
    }
}

fn read_session(sources: &Sources, session: &Session, span: &Span, conversation: &mut Conversation)
    -> Option<io::Result<bool>>
{
    let adapter = provider::for_tool(&session.tool)?;
    let mut result = adapter.read(sources, session, &session.id, span, conversation);
    if session.members.is_empty() { return result; }

    // Each child has its own parser state. Keep the root ID and user prompts separate.
    let mut seen: HashSet<_> = conversation.exchanges.iter().flat_map(|exchange| &exchange.turns)
        .filter_map(|turn| turn.response_id.clone()).collect();
    for member in &session.members
    {
        let mut child = Conversation::default();
        let Some(read) = adapter.read(sources, session, &member.id, span, &mut child) else { continue };
        result = Some(match (result, read)
        {
            (Some(Err(error)), _) | (_, Err(error)) => Err(error),
            (Some(Ok(partial)), Ok(more)) => Ok(partial || more),
            (None, other) => other,
        });
        let mut group = Exchange {
            id: conversation.exchanges.len(),
            member_id: Some(child.native_id.unwrap_or_else(|| adapter.key(&member.id).to_owned())),
            background_review: member.review,
            ..Exchange::default()
        };
        for turn in child.exchanges.into_iter().flat_map(|exchange| exchange.turns)
        {
            if turn.response_id.as_ref().is_some_and(|id| !seen.insert(id.clone())) { continue; }
            group.add(turn);
        }
        if !group.turns.is_empty() { conversation.exchanges.push(group); }
    }
    result
}

pub fn read(sources: &Sources, mut session: Session, span: &Span, sort: Sort, page: u32) -> Detail
{
    enrich_sessions(sources, std::slice::from_mut(&mut session));
    let mut conversation = Conversation::default();
    let result = read_session(sources, &session, span, &mut conversation);
    if conversation.native_id.is_some() { session.native_id = conversation.native_id; }
    let observed_tokens = conversation.exchanges.iter().map(|group| group.tokens).sum();
    let status = match result
    {
        None => "missing",
        Some(Err(_)) if observed_tokens == 0 => "unreadable",
        Some(Ok(true) | Err(_)) => "partial",
        Some(Ok(false)) if observed_tokens != session.usage.tokens => "partial",
        Some(Ok(false)) => "ready",
    };
    let mut exchanges = conversation.exchanges;
    let total = exchanges.len();
    exchanges.sort_by(|a, b| {
        let by_time = || b.last_used_at.cmp(&a.last_used_at).then_with(|| b.id.cmp(&a.id));
        match sort
        {
            Sort::Newest => by_time(),
            Sort::Tokens => b.tokens.cmp(&a.tokens).then_with(by_time),
        }
    });
    let offset = page as usize * PAGE_SIZE as usize;
    let mut exchanges: Vec<_> = exchanges.into_iter().skip(offset).take(PAGE_SIZE as usize).collect();
    timing::populate(sources, &session, &mut exchanges);
    Detail { session, exchanges, status, total, observed_tokens }
}

fn records(path: &Path, tolerate_end: bool, record: impl FnMut(Value) -> bool) -> io::Result<bool>
{
    records_matching(path, tolerate_end, |_| true, record)
}

fn records_matching(
    path: &Path, tolerate_end: bool, keep: impl Fn(&[u8]) -> bool, mut record: impl FnMut(Value) -> bool,
) -> io::Result<bool>
{
    let mut source = BufReader::new(File::open(path)?);
    let compressed = source.fill_buf()?.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]);
    if compressed
    {
        let mut decoder = zstd::stream::read::Decoder::with_buffer(source)?;
        decoder.window_log_max(26)?;
        read_lines(BufReader::new(decoder), tolerate_end, keep, &mut record)
    }
    else
    {
        read_lines(source, false, keep, &mut record)
    }
}

fn read_lines(
    mut input: impl BufRead, tolerate_end: bool, keep: impl Fn(&[u8]) -> bool, mut record: impl FnMut(Value) -> bool,
) -> io::Result<bool>
{
    let mut line = Vec::new();
    loop
    {
        line.clear();
        match (&mut input).take(MAX_LINE as u64 + 1).read_until(b'\n', &mut line)
        {
            Ok(0) => return Ok(false),
            Ok(_) if !keep(&line) =>
            {
                if line.last() != Some(&b'\n') { input.skip_until(b'\n')?; }
                if line.capacity() > 1024 * 1024 { line = Vec::new(); }
                continue;
            }
            Ok(_) if line.len() > MAX_LINE => return Err(io::Error::new(io::ErrorKind::InvalidData, "Transcript record too large")),
            Ok(_) => {}
            Err(error) if tolerate_end && (error.kind() == io::ErrorKind::UnexpectedEof || error.to_string().contains("incomplete frame")) => return Ok(true),
            Err(error) => return Err(error),
        }
        if let Ok(record_value) = serde_json::from_slice(&line)
        {
            if !record(record_value) { return Ok(false); }
        }
        // One enormous JSONL row should not determine the rest of the scan's working set.
        if line.capacity() > 1024 * 1024 { line = Vec::new(); }
    }
}

fn text(value: &Value) -> Option<&str>
{
    value.as_str().map(str::trim).filter(|text| !text.is_empty())
}

pub(crate) fn time(value: &Value) -> Option<i64>
{
    value.as_i64().or_else(|| DateTime::parse_from_rfc3339(value.as_str()?).ok().map(|time| time.timestamp_millis()))
        .filter(|value| *value > 0)
}

fn summary(text: &str) -> Option<String>
{
    let clean = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = clean.chars();
    let mut preview: String = chars.by_ref().take(240).collect();
    if chars.next().is_some() { preview.push('…'); }
    (!preview.is_empty()).then_some(preview)
}

fn content_prompt<'a>(parts: impl Iterator<Item = &'a Value>, textual: &str, image: &str) -> Option<String>
{
    let mut words = Vec::new();
    let mut images = 0;
    for part in parts
    {
        match part["type"].as_str()
        {
            Some(kind) if kind == textual =>
            {
                if let Some(word) = text(&part["text"]) { words.push(word.to_owned()); }
            }
            Some(kind) if kind == image => images += 1,
            _ => {}
        }
    }
    if images > 0 { words.insert(0, image_label(images)); }
    summary(&words.join(" "))
}

fn image_label(count: usize) -> String
{
    match count
    {
        0 => String::new(),
        1 => "[image]".to_owned(),
        _ => format!("[{count} images]"),
    }
}

fn number(value: &Value) -> Option<u64>
{
    value.as_u64().filter(|value| *value <= i64::MAX as u64)
}

fn add_tool(tools: &mut Vec<String>, name: Option<&str>)
{
    if let Some(name) = name.map(str::trim).filter(|name| !name.is_empty())
    {
        if !tools.iter().any(|value| value == name)
        {
            tools.push(name.chars().take(100).collect());
        }
    }
}

#[cfg(test)]
mod tests
{
    use super::*;
    use crate::{cache::{Cache, Report}, model::Period, settings::ToolSelection};
    use serde_json::json;
    use std::fs;

    pub(super) fn session(tool: &str, id: &str) -> Session
    {
        Session {
            tool: tool.into(), id: id.into(), title: String::new(), models: Vec::new(), last_used_at: None,
            usage: Default::default(), metrics: Default::default(), model_usage: Vec::new(), native_id: None,
            reasoning_effort: None, latest_model: None, archived: false, activity: None, context: None, sources: Vec::new(),
            device_id: None, device_name: None, members: Vec::new(),
        }
    }

    #[test]
    fn codex_detail_groups_rollout_and_uuid_links_without_replaying_responses()
    {
        let home = std::env::temp_dir().join(format!("token-monitor-lite-members-{}", std::process::id()));
        let sources = Sources::from_home(Some(home.clone()));
        let dir = sources.codex_sessions();
        fs::create_dir_all(&dir).unwrap();
        let uuid = "00000000-0000-0000-0000-000000000001";
        let main = format!("rollout-2026-12-01T01-02-03-{uuid}");
        let request = |id, n| json!({"type":"token_usage_record","payload":{"response_id":id,"usage":{"input_tokens":n}}});
        let write = |id: &str, rows: Vec<Value>| {
            let mut log = rows.iter().map(Value::to_string).collect::<Vec<_>>().join("\n");
            log.push_str("\n{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_complete\"}}\n");
            fs::write(dir.join(format!("{id}.jsonl")), log).unwrap();
        };
        write(&main, vec![json!({"type":"event_msg","payload":{"type":"user_message","message":"Main"}}), request("a", 40)]);
        write("worker", vec![request("a", 40), request("b", 20)]);
        write("approval", vec![request("c", 5)]);
        let mut report: Report = serde_json::from_value(json!({
            "entries":[
                {"client":"codex","sessionId":main,"model":"a","input":40,"messageCount":1},
                {"client":"codex","sessionId":"worker","model":"a","input":20,"messageCount":1},
                {"client":"codex","sessionId":"approval","model":"codex-auto-review","input":5,"messageCount":1},
                {"client":"codex","sessionId":"unlinked","model":"codex-auto-review","input":2}
            ],
            "sessions":[
                {"client":"codex","sessionId":main,"title":"Private"},
                {"client":"codex","sessionId":"worker","parentSessionId":uuid},
                {"client":"codex","sessionId":"approval","parentSessionId":"worker"}
            ]
        })).unwrap();
        prepare_sessions(&sources, &mut report.sessions, false);
        let db = home.join("cache.sqlite");
        let cache = Cache::new(db.clone()).unwrap();
        let period = Period::AllTime;
        cache.replace(period, "all", 1, report, |_| (None, true)).unwrap();
        assert_eq!(cache.summary(period, "all").unwrap().usage.tokens, 67);
        let orphan = cache.session(period, "all", "codex", "unlinked").unwrap().unwrap();
        assert!(orphan.metrics.background_review);
        let root = cache.session(period, "all", "codex", &main).unwrap().unwrap();
        assert!(root.title.is_empty());
        assert_eq!((root.metrics.calls, root.members.len()), (Some(3), 2));
        let span = Span { zone: chrono_tz::UTC, start: None, end: None };
        let page = read(&sources, root, &span, Sort::Tokens, 0);
        assert_eq!((page.status, page.total, page.observed_tokens), ("ready", 3, 65));
        assert_eq!(page.exchanges[0].prompt.as_deref(), Some("Main"));
        assert_eq!(page.exchanges[1].member_id.as_deref(), Some("worker"));
        assert_eq!(page.exchanges[1].tokens, 20);
        assert_eq!(page.exchanges[2].member_id.as_deref(), Some("approval"));
        assert!(page.exchanges[2].background_review);

        let _ = fs::remove_file(dir.join(format!("{main}.jsonl")));
        let _ = fs::remove_file(dir.join("worker.jsonl"));
        let _ = fs::remove_file(dir.join("approval.jsonl"));
        let _ = fs::remove_file(db);
        let _ = fs::remove_dir(dir);
        let _ = fs::remove_dir(sources.codex_root());
        let _ = fs::remove_dir(home);
    }

    #[test]
    fn every_tracked_tool_has_a_reader_for_both_session_views()
    {
        for tool in ToolSelection::IDS
        {
            assert!(provider::for_tool(tool).is_some(), "{tool}");
        }
    }
}

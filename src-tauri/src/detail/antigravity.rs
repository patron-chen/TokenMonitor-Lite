use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, UNIX_EPOCH},
};

use rusqlite::{Connection, OpenFlags, OptionalExtension};

use super::{add_tool, summary, Conversation, Exchange, Span, TokenCounts, Turn};

const USER_INPUT: i64 = 14;
const PLANNER_RESPONSE: i64 = 15;
const USER_EXPLICIT: u64 = 4;

#[derive(Default)]
struct Steps
{
    by_index: HashMap<i64, Step>,
    response_index: HashMap<String, i64>,
    generation_index: HashMap<i64, i64>,
    prompts: BTreeMap<i64, (Option<i64>, Option<String>)>,
}

#[derive(Default)]
struct Step
{
    time: Option<i64>,
    tools: Vec<String>,
}

pub(super) fn read(
    paths: &[PathBuf], models: &[String], span: &Span, conversation: &mut Conversation,
) -> io::Result<bool>
{
    let mut seen = HashSet::new();
    let mut failure = None;
    for path in paths
    {
        conversation.begin(Exchange::default());
        if let Err(error) = read_database(path, models, span, conversation, &mut seen)
        {
            failure = Some(io::Error::other(error));
        }
    }
    failure.map_or(Ok(false), Err)
}

pub(super) fn latest_effort(paths: &[PathBuf]) -> Option<String>
{
    paths.iter().filter_map(|path|
    {
        let effort = read_latest_effort(path).ok().flatten()?;
        let modified = fs::metadata(path).and_then(|file| file.modified()).ok();
        Some((modified, effort))
    }).max_by_key(|(modified, _)| *modified).and_then(|(_, effort)| effort)
}

fn read_latest_effort(path: &Path) -> rusqlite::Result<Option<Option<String>>>
{
    let mut db = open(path)?;
    let tx = db.transaction()?;
    let mut select = tx.prepare("SELECT data FROM gen_metadata ORDER BY idx DESC")?;
    let mut rows = select.query([])?;
    while let Some(row) = rows.next()?
    {
        let blob: Vec<u8> = row.get(0)?;
        if let Some((chat, _, _)) = generation(&blob)
        {
            // Keep a missing level on the latest generation distinct from an empty database.
            let effort = generation_effort(&blob, chat, &executor_efforts(&tx));
            return Ok(Some(effort.map(str::to_owned)));
        }
    }
    Ok(None)
}

fn open(path: &Path) -> rusqlite::Result<Connection>
{
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.busy_timeout(Duration::from_millis(500))?;
    Ok(db)
}

fn read_database(
    path: &Path, models: &[String], span: &Span,
    conversation: &mut Conversation, seen: &mut HashSet<String>,
) -> rusqlite::Result<()>
{
    let mut db = open(path)?;
    // Read steps, executor settings and generations from the same committed WAL view.
    let tx = db.transaction()?;
    let metering = conversation.metering.is_some();
    let steps = load_steps(&tx, metering)?;
    let efforts = (!metering).then(|| executor_efforts(&tx));
    let fallback = tx.query_row(
        "SELECT data FROM trajectory_metadata_blob LIMIT 1", [], |row| row.get::<_, Vec<u8>>(0),
    ).optional().ok().flatten().and_then(|data| bytes(&data, 2).and_then(timestamp))
        .or_else(|| fs::metadata(path).ok()?.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_millis().try_into().ok());
    let mut select = tx.prepare("SELECT idx, data FROM gen_metadata ORDER BY idx")?;
    let mut generations = select.query([])?;
    let mut last_prompt = None;
    while let Some(row) = generations.next()?
    {
        let index: i64 = row.get(0)?;
        let blob: Vec<u8> = row.get(1)?;
        let Some((chat, usage, counts)) = generation(&blob) else { continue };
        let response = string(usage, 11);
        if response.is_some_and(|id| !seen.insert(id.to_owned())) { continue; }
        let step_id = number(&blob, 2).or_else(|| bytes(&blob, 2).and_then(|mut packed| varint(&mut packed)))
            .and_then(|id| i64::try_from(id).ok())
            .filter(|id| steps.by_index.contains_key(id))
            .or_else(|| response.and_then(|id| steps.response_index.get(id).copied()))
            .or_else(|| steps.generation_index.get(&index).copied());
        let step = step_id.and_then(|id| steps.by_index.get(&id));
        // Recent IDE records put the generation clock on the linked planner step.
        let recorded_at = bytes(chat, 9).and_then(|time| bytes(time, 4)).and_then(timestamp)
            .or_else(|| step.and_then(|step| step.time));
        // A database modification time cannot place an individual request in a quota window.
        let at = if metering { recorded_at } else { recorded_at.or(fallback) };
        if let Some((id, (prompt_at, prompt))) = step_id.and_then(|id| steps.prompts.range(..id).next_back())
        {
            if last_prompt != Some(*id)
            {
                conversation.begin(Exchange { prompt: prompt.clone(), prompt_at: *prompt_at, ..Exchange::default() });
                last_prompt = Some(*id);
            }
        }
        let model = string(chat, 19).filter(|name| !name.eq_ignore_ascii_case("auto"))
            .map(model_alias).map(str::to_owned)
            .or_else(|| (models.len() == 1 && models[0] != "unknown").then(|| models[0].clone()));
        let tools = step.map(|step| step.tools.clone()).unwrap_or_default();
        let timing = recorded_at.and_then(|_| generation_timing(chat));
        let effort = efforts.as_ref().and_then(|efforts| generation_effort(&blob, chat, efforts)).map(str::to_owned);
        let mut turn = Turn::new(at, model, tools, counts, "reply", effort).with_timing(timing);
        turn.response_id = response.map(str::to_owned);
        if metering && turn.response_id.is_none()
        {
            turn.response_id = Some(format!("gen:{}:{index}", path.file_stem().unwrap_or_default().to_string_lossy()));
        }
        conversation.add(span, turn, step_id.is_none() || last_prompt.is_none());
    }
    Ok(())
}

fn generation_timing(chat: &[u8]) -> Option<super::TranscriptTiming>
{
    // The two protobuf durations are first-token wait and the remaining stream.
    fn nanos(mut value: &[u8]) -> Option<u64>
    {
        let (mut seconds, mut nanos) = (0_u64, 0_u64);
        while !value.is_empty()
        {
            match read_field(&mut value)?
            {
                (1, Wire::Number(value)) => seconds = value,
                (2, Wire::Number(value)) => nanos = value,
                (1 | 2, _) => return None,
                _ => {}
            }
        }
        if nanos >= 1_000_000_000 { return None; }
        seconds.checked_mul(1_000_000_000)?.checked_add(nanos)
    }
    let first = nanos(bytes(chat, 11)?)?;
    let elapsed = first.checked_add(nanos(bytes(chat, 12)?)?)? / 1_000_000;
    super::TranscriptTiming::from_elapsed(elapsed, Some(first / 1_000_000))
}

fn load_steps(db: &Connection, metering: bool) -> rusqlite::Result<Steps>
{
    let mut steps = Steps::default();
    let mut columns = db.prepare("PRAGMA table_info(steps)")?;
    let names = columns.query_map([], |row| row.get::<_, String>(1))?.collect::<rusqlite::Result<Vec<_>>>()?;
    if names.is_empty() { return Ok(steps); }
    let payload = if names.iter().any(|col| col == "step_payload") { "step_payload" } else { "NULL" };
    let kinds = if metering { "(15)" } else { "(14, 15)" };
    let mut select = db.prepare(&format!("SELECT idx, step_type, metadata, {payload} FROM steps WHERE step_type IN {kinds}"))?;
    let mut rows = select.query([])?;
    while let Some(row) = rows.next()?
    {
        let index: i64 = row.get(0)?;
        let kind: i64 = row.get(1)?;
        let metadata: Option<Vec<u8>> = row.get(2)?;
        let payload: Option<Vec<u8>> = row.get(3)?;
        let metadata = metadata.as_deref().or_else(|| payload.as_deref().and_then(|payload| bytes(payload, 5))).unwrap_or_default();
        let at = bytes(metadata, 1).and_then(timestamp);
        if kind == USER_INPUT
        {
            if number(metadata, 3).is_some_and(|source| source != USER_EXPLICIT) { continue; }
            let user = payload.as_deref().and_then(|blob| bytes(blob, 19));
            let prompt = user.and_then(|blob| string(blob, 1).or_else(|| string(blob, 2))).and_then(prompt_summary);
            // File-only interactions are explicit input boundaries even without prompt text.
            if prompt.is_some() || number(metadata, 3) == Some(USER_EXPLICIT)
            {
                steps.prompts.insert(index, (at, prompt));
            }
        }
        if kind == PLANNER_RESPONSE
        {
            if let Some(response) = bytes(metadata, 9).and_then(|model| string(model, 11))
            {
                steps.response_index.insert(response.to_owned(), index);
            }
            if let Some(generation) = bytes(metadata, 20).and_then(|info| number(info, 3)).and_then(|id| i64::try_from(id).ok())
            {
                steps.generation_index.insert(generation, index);
            }
            let mut tools = Vec::new();
            if let Some(planner) = payload.as_deref().filter(|_| !metering).and_then(|blob| bytes(blob, 20))
            {
                let mut reader = planner;
                while let Some((tag, field)) = read_field(&mut reader)
                {
                    if let (7, Wire::Bytes(call)) = (tag, field) { add_tool(&mut tools, string(call, 2)); }
                }
            }
            steps.by_index.insert(index, Step { time: at, tools });
        }
    }
    Ok(steps)
}

fn prompt_summary(prompt: &str) -> Option<String>
{
    let prompt = prompt.split_once("<USER_REQUEST>").and_then(|(_, rest)| rest.split_once("</USER_REQUEST>").map(|(request, _)| request))
        .unwrap_or(prompt);
    summary(prompt)
}

fn generation(blob: &[u8]) -> Option<(&[u8], &[u8], TokenCounts)>
{
    let chat = bytes(blob, 1)?;
    let usage = bytes(chat, 4)?;
    let counts = parse_usage(usage);
    (counts.total() > 0).then_some((chat, usage, counts))
}

fn executor_efforts(db: &Connection) -> HashMap<Vec<u8>, &'static str>
{
    // Older databases can omit executor metadata. Their generation rows remain readable.
    let Ok(mut select) = db.prepare("SELECT data FROM executor_metadata") else { return HashMap::new() };
    let Ok(rows) = select.query_map([], |row| row.get::<_, Vec<u8>>(0)) else { return HashMap::new() };
    rows.filter_map(Result::ok).filter_map(|blob|
    {
        let executor = bytes(&blob, 9)?;
        let model = string(bytes(bytes(&blob, 10)?, 1)?, 28)?;
        let effort = variant_effort(model).or_else(|| variant_effort(model_alias(model)))?;
        Some((executor.to_vec(), effort))
    }).collect()
}

fn generation_effort(blob: &[u8], chat: &[u8], efforts: &HashMap<Vec<u8>, &'static str>) -> Option<&'static str>
{
    // The generation's executor ID selects its own configured model variant.
    bytes(blob, 4).and_then(|executor| efforts.get(executor).copied())
        .or_else(|| string(chat, 19).map(model_alias).and_then(variant_effort))
}

fn variant_effort(model: &str) -> Option<&'static str>
{
    if !["gemini-", "claude-", "gpt-oss-"].into_iter().any(|prefix| model.starts_with(prefix))
    {
        return None;
    }
    ["extra-low", "extra-high", "minimal", "low", "medium", "high", "xhigh", "max"].into_iter()
        .find(|&level| model.strip_suffix(level).is_some_and(|prefix| prefix.ends_with('-')))
}

fn parse_usage(usage: &[u8]) -> TokenCounts
{
    // Tokscale's current schema maps field 1 to an enum, field 9 to thinking,
    // and field 10 to response text. The total output field includes both.
    let reasoning = number(usage, 9);
    let output = number(usage, 10).filter(|amount| *amount > 0)
        .or_else(|| number(usage, 3).map(|total| total.saturating_sub(reasoning.unwrap_or(0))));
    TokenCounts {
        input: number(usage, 2), output, cache_write: number(usage, 4), cache_read: number(usage, 5), reasoning,
    }
}

fn model_alias(model: &str) -> &str
{
    match model
    {
        "gemini-3-flash-a" | "gemini-3-flash-b" | "gemini-3-flash-agent" |
        "model_placeholder_m132" | "model_placeholder_m133" => "gemini-3.5-flash-high",
        "gemini-3.5-flash-low" | "model_placeholder_m20" => "gemini-3.5-flash-medium",
        "model_placeholder_m187" => "gemini-3.5-flash-extra-low",
        _ => model,
    }
}

enum Wire<'a>
{
    Number(u64),
    Bytes(&'a [u8]),
    Fixed,
}

fn varint(data: &mut &[u8]) -> Option<u64>
{
    let mut value = 0_u64;
    for shift in (0..64).step_by(7)
    {
        let (&byte, rest) = data.split_first()?;
        *data = rest;
        if shift == 63 && byte > 1 { return None; }
        value |= u64::from(byte & 0x7f) << shift;
        if byte < 128 { return Some(value); }
    }
    None
}

fn read_field<'a>(data: &mut &'a [u8]) -> Option<(u64, Wire<'a>)>
{
    let header = varint(data)?;
    let value = match header & 7
    {
        0 => Wire::Number(varint(data)?),
        2 =>
        {
            let size = usize::try_from(varint(data)?).ok()?;
            let (value, rest) = data.split_at_checked(size)?;
            *data = rest;
            Wire::Bytes(value)
        }
        1 | 5 =>
        {
            *data = data.get(if header & 7 == 1 { 8.. } else { 4.. })?;
            Wire::Fixed
        }
        _ => return None,
    };
    Some((header >> 3, value))
}

fn number(mut data: &[u8], wanted: u64) -> Option<u64>
{
    while let Some((tag, value)) = read_field(&mut data)
    {
        if let (true, Wire::Number(value)) = (tag == wanted, value)
        {
            return (value <= i64::MAX as u64).then_some(value);
        }
    }
    None
}

fn bytes(mut data: &[u8], wanted: u64) -> Option<&[u8]>
{
    while let Some((tag, value)) = read_field(&mut data)
    {
        if let (true, Wire::Bytes(value)) = (tag == wanted, value) { return Some(value); }
    }
    None
}

fn string(data: &[u8], tag: u64) -> Option<&str>
{
    std::str::from_utf8(bytes(data, tag)?).ok().map(str::trim).filter(|value| !value.is_empty())
}

fn timestamp(data: &[u8]) -> Option<i64>
{
    let seconds = number(data, 1)?;
    let nanos = number(data, 2).unwrap_or(0);
    if seconds == 0 || nanos >= 1_000_000_000 { return None; }
    i64::try_from(seconds.checked_mul(1_000)?.checked_add(nanos / 1_000_000)?).ok()
}

#[cfg(test)]
mod tests
{
    use super::*;
    use crate::model::Period;
    use chrono::{DateTime, Utc, Weekday};

    fn var(mut number: u64) -> Vec<u8>
    {
        let mut bytes = Vec::new();
        while number > 127 { bytes.push((number as u8 & 127) | 128); number >>= 7; }
        bytes.push(number as u8);
        bytes
    }

    fn v(field: u64, value: u64) -> Vec<u8>
    {
        [var(field * 8), var(value)].concat()
    }

    fn b(field: u64, value: &[u8]) -> Vec<u8>
    {
        [var(field * 8 + 2), var(value.len() as u64), value.to_vec()].concat()
    }

    #[test]
    fn agent_databases_and_non_text_input_have_separate_detail_groups()
    {
        use crate::{cache::{Cache, Report}, sources::Sources};
        use serde_json::json;

        let home = std::env::temp_dir().join(format!("token-monitor-lite-ag-family-{}", std::process::id()));
        let root = home.join(".gemini/antigravity");
        let dir = root.join("conversations");
        fs::create_dir_all(&dir).unwrap();
        let catalog = root.join("conversation_summaries.db");
        Connection::open(&catalog).unwrap().execute_batch("
            CREATE TABLE conversation_summaries(conversation_id TEXT PRIMARY KEY, title TEXT, parent_conversation_id TEXT);
            INSERT INTO conversation_summaries VALUES ('main', 'Main task', ''), ('worker', '', 'main'), ('agent', '', 'worker');
        ").unwrap();
        let timestamp = 1_795_108_009;
        let create = |id: &str, inputs: [u64; 2]| {
            let db = Connection::open(dir.join(format!("{id}.db"))).unwrap();
            db.execute_batch("CREATE TABLE gen_metadata(idx INTEGER, data BLOB);
                CREATE TABLE steps(idx INTEGER, step_type INTEGER, metadata BLOB, step_payload BLOB);").unwrap();
            for (step, input) in [(1, inputs[0]), (3, inputs[1])]
            {
                let meta = b(1, &v(1, timestamp + step));
                let data = [b(1, &b(4, &v(2, input))), v(2, step)].concat();
                db.execute("INSERT INTO steps VALUES (?1,15,?2,NULL)", rusqlite::params![step,meta]).unwrap();
                db.execute("INSERT INTO gen_metadata VALUES (?1,?2)", rusqlite::params![step,data]).unwrap();
            }
            db
        };
        let main = create("main", [10, 20]);
        main.execute("INSERT INTO steps VALUES (0,14,?1,?2)", rusqlite::params![v(3,4),b(19, &b(2, b"First"))]).unwrap();
        let event = [v(3,4), b(1, &v(1, timestamp + 2))].concat();
        main.execute("INSERT INTO steps VALUES (2,14,?1,?2)", rusqlite::params![event,b(19, &b(7, &b(1, b"file:///plan")))]).unwrap();
        drop(main);
        drop(create("agent", [30, 40]));

        let sources = Sources::from_home(Some(home.clone()));
        let file = home.join("cache.sqlite");
        let cache = Cache::new(file.clone()).unwrap();
        let mut report: Report = serde_json::from_value(json!({
            "entries": [
                {"client":"antigravity-extension","model":"a","sessionId":"main","input":30,"messageCount":2},
                {"client":"antigravity-extension","model":"a","sessionId":"agent","input":70,"messageCount":2}
            ],
            "sessions": [
                {"client":"antigravity-extension","sessionId":"main"},
                {"client":"antigravity-extension","sessionId":"agent","title":"Worker"}
            ]
        })).unwrap();
        super::super::prepare_sessions(&sources, &mut report.sessions, true);
        cache.replace(Period::AllTime, "all", 1, report, |_| (None, true)).unwrap();
        let session = cache.session(Period::AllTime, "all", "antigravity", "main").unwrap().unwrap();
        assert_eq!(session.title, "Main task");
        assert_eq!(session.members[0].id, "agent");
        assert_eq!(session.metrics.calls, Some(4));
        let span = Span::new(Period::AllTime, Utc::now(), chrono_tz::UTC, Weekday::Mon);
        let detail = super::super::read(&sources, session, &span, super::super::Sort::Tokens, 0);
        assert_eq!(detail.status, "ready");
        assert_eq!((detail.total, detail.observed_tokens), (3, 100));
        let groups = detail.exchanges;
        assert_eq!(groups[0].member_id.as_deref(), Some("agent"));
        assert_eq!((groups[0].turns.len(), groups[0].tokens), (2, 70));
        assert_eq!(groups[1].prompt_at, Some((timestamp as i64 + 2) * 1000));
        assert!(groups[1].prompt.is_none());
        assert_eq!(groups[2].prompt.as_deref(), Some("First"));
        assert_eq!(groups[2].tokens, 10);

        let _ = fs::remove_file(file);
        let _ = fs::remove_file(dir.join("main.db"));
        let _ = fs::remove_file(dir.join("agent.db"));
        let _ = fs::remove_file(catalog);
        let _ = fs::remove_dir(dir);
        let _ = fs::remove_dir(root);
        let _ = fs::remove_dir(home.join(".gemini"));
        let _ = fs::remove_dir(home);
    }

    #[test]
    fn reads_linked_sqlite_usage_and_prompt_before_checkpoint()
    {
        let home = std::env::temp_dir().join(format!("token-monitor-lite-ag-{}", std::process::id()));
        let dir = home.join(".gemini/antigravity-cli/conversations");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("fixture.db");
        let timestamp = 1_795_108_009_u64;
        let writer = Connection::open(&path).unwrap();
        writer.pragma_update(None, "journal_mode", "WAL").unwrap();
        writer.execute_batch("CREATE TABLE gen_metadata(idx INTEGER,data BLOB);
            CREATE TABLE executor_metadata(idx INTEGER,data BLOB);
            CREATE TABLE steps(idx INTEGER,step_type INTEGER,metadata BLOB,step_payload BLOB);").unwrap();
        let executor = |id, variant| [b(9, id), b(10, &b(1, &b(28, variant)))].concat();
        writer.execute("INSERT INTO executor_metadata VALUES (0,?1)", [executor(b"first", b"gemini-3.5-flash-medium")]).unwrap();
        writer.execute("INSERT INTO executor_metadata VALUES (1,?1)", [executor(b"second", b"gemini-4-neon-xhigh")]).unwrap();
        let data = [
            v(1, 550), v(2, 20), v(3, 9), v(5, 12), v(9, 7), v(10, 2), b(11, b"fixture-response"),
        ].concat();
        let chat = [b(4, &data), b(9, &b(4, &v(1, timestamp))),
            b(11, &v(2, 250_000_000)), b(12, &v(2, 750_000_000)), b(19, b"gemini-3-flash-a")].concat();
        let planner = b(20, &b(7, &b(2, b"list_directory")));
        let prompt = b(19, &b(1, b"<USER_REQUEST>Inspect the project</USER_REQUEST>"));
        writer.execute("INSERT INTO steps VALUES (0,14,?1,?2)", rusqlite::params![v(3,4),prompt]).unwrap();
        let step = [b(1, &v(1, timestamp)), b(9, &b(11, b"fixture-response"))].concat();
        writer.execute("INSERT INTO steps VALUES (1,15,?1,?2)", rusqlite::params![step,planner]).unwrap();
        writer.execute("INSERT INTO gen_metadata VALUES (0,?1)", [[b(1, &chat), b(4, b"first")].concat()]).unwrap();
        // Recent IDE rows carry the clock on the linked planner step.
        let usage = [v(2, 20), v(3, 225), v(9, 5), v(10, 220)].concat();
        let chat = [b(4, &usage), b(9, &b(2, &v(1, 42))),
            b(11, &[v(1, 1), v(2, 250_000_000)].concat()),
            b(12, &[v(1, 1), v(2, 750_000_000)].concat())].concat();
        let gen = [b(1, &chat), b(2, &var(7)), b(4, b"second")].concat();
        writer.execute("INSERT INTO steps VALUES (7,15,?1,NULL)", [b(1, &v(1, timestamp + 5))]).unwrap();
        writer.execute("INSERT INTO gen_metadata VALUES (1,?1)", [gen]).unwrap();
        let now = DateTime::<Utc>::from_timestamp(timestamp as i64, 0).unwrap();
        let span = Span::new(Period::Today, now, chrono_tz::Asia::Shanghai, Weekday::Mon);
        let sources = crate::sources::Sources::from_home(Some(home.clone()));
        let mut session = super::super::tests::session("antigravity", "fixture");
        session.sources.push("antigravity-cli".into());
        session.usage.tokens = 286;
        super::super::enrich_sessions(&sources, std::slice::from_mut(&mut session));
        assert_eq!(serde_json::to_value(&session).unwrap()["reasoningEffort"], "xhigh");
        let detail = super::super::read(&sources, session, &span, super::super::Sort::Newest, 0);
        assert_eq!(detail.status, "ready");
        let response = serde_json::to_value(&detail).unwrap();
        assert_eq!(response["session"]["reasoningEffort"], "xhigh");
        assert_eq!(response["exchanges"][0]["turns"][0]["reasoningEffort"], "medium");
        assert_eq!(detail.exchanges[0].prompt.as_deref(), Some("Inspect the project"));
        let turn = &detail.exchanges[0].turns[0];
        assert_eq!(turn.tokens, 41);
        assert_eq!(turn.model.as_deref(), Some("gemini-3.5-flash-high"));
        assert_eq!(turn.reasoning_effort.as_deref(), Some("medium"));
        assert_eq!(turn.timing, super::super::TranscriptTiming::from_elapsed(1000, Some(250)));
        assert_eq!(turn.tools, ["list_directory"]);
        let modern = &detail.exchanges[0].turns[1];
        assert_eq!(modern.reasoning_effort.as_deref(), Some("xhigh"));
        assert_eq!(modern.at, Some((timestamp as i64 + 5) * 1000));
        assert_eq!(modern.counts.output, Some(220));
        assert_eq!(modern.timing, super::super::TranscriptTiming::from_elapsed(3000, Some(1250)));
        assert_eq!(latest_effort(std::slice::from_ref(&path)).as_deref(), Some("xhigh"));
        // Estimate only timestamped generations, even when an undated row has billable usage.
        writer.execute("INSERT INTO gen_metadata VALUES (2,?1)", [b(1, &b(4, &usage))]).unwrap();
        assert_eq!(latest_effort(std::slice::from_ref(&path)), None);
        let metered = super::super::read_metered("antigravity", &path, 0, |_| {}).unwrap();
        assert!(metered.partial);
        assert_eq!(metered.requests.len(), 2);
        assert_eq!(metered.requests[0].counts.total(), 41);
        assert_eq!(metered.requests[0].model.as_deref(), Some("gemini-3.5-flash-high"));
        assert_eq!(metered.requests[1].at, (timestamp as i64 + 5) * 1000);
        drop(writer);
        let _ = fs::remove_file(path);
        let _ = fs::remove_dir(dir);
        let _ = fs::remove_dir(home.join(".gemini/antigravity-cli"));
        let _ = fs::remove_dir(home.join(".gemini"));
        let _ = fs::remove_dir(home);
    }

    #[test]
    fn recognizes_legacy_model_variants_without_guessing_a_level_for_thinking()
    {
        let efforts = executor_efforts(&Connection::open_in_memory().unwrap());
        let from_model = |model| generation_effort(&[], &b(19, model), &efforts);
        assert_eq!(variant_effort("gemini-3.5-flash-low"), Some("low"));
        assert_eq!(from_model(b"model_placeholder_m187"), Some("extra-low"));
        assert_eq!(from_model(b"gemini-4-neon"), None);
        assert_eq!(from_model(b"claude-opus-4-6-thinking"), None);
    }
}

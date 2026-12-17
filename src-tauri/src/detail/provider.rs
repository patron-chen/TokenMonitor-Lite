use std::{collections::HashMap, io};

use crate::{
    cache::{Entry, SessionMeta},
    model::{tool_for, Session, Span},
    session_metadata::CodexMetadata,
    sources::{codex_index_id, Sources},
};

use super::{antigravity, codex, dsh, Conversation};

// Each adapter reads one native session. The cache and detail page own grouping and totals.
pub(super) trait SessionProvider
{
    fn tool(&self) -> &'static str;
    fn prepare(&self, sources: &Sources, sessions: &mut [SessionMeta], titles: bool);
    fn key<'a>(&self, id: &'a str) -> &'a str { id }
    fn is_review(&self, _entry: &Entry) -> bool { false }
    fn enrich(&self, sources: &Sources, sessions: &mut [Session]);
    fn read(&self, sources: &Sources, session: &Session, id: &str, span: &Span, out: &mut Conversation)
        -> Option<io::Result<bool>>;
}

struct Codex;
struct Antigravity;
struct DeepSeek;

const PROVIDERS: [&dyn SessionProvider; 3] = [&Codex, &Antigravity, &DeepSeek];

pub(super) fn for_tool(tool: &str) -> Option<&'static dyn SessionProvider>
{
    PROVIDERS.into_iter().find(|item| item.tool() == tool)
}

pub(crate) fn prepare_sessions(sources: &Sources, sessions: &mut [SessionMeta], titles: bool)
{
    // A child's own title must not become the main title when only the child was active.
    for row in sessions.iter_mut().filter(|row| row.parent_session_id.is_some()) { row.title = None; }
    for adapter in PROVIDERS
    {
        if sessions.iter().any(|row| tool_for(&row.source) == Some(adapter.tool()))
        {
            adapter.prepare(sources, sessions, titles);
        }
    }
    // Title sharing never controls whether the parent links are resolved.
    if !titles
    {
        for row in sessions { row.title = None; }
    }
}

pub(crate) fn enrich_sessions(sources: &Sources, sessions: &mut [Session])
{
    for adapter in PROVIDERS
    {
        if sessions.iter().any(|row| row.tool == adapter.tool()) { adapter.enrich(sources, sessions); }
    }
}

impl SessionProvider for Codex
{
    fn tool(&self) -> &'static str { "codex" }

    fn prepare(&self, sources: &Sources, sessions: &mut [SessionMeta], titles: bool)
    {
        if titles { sources.fill_codex_titles(sessions); }
    }

    fn key<'a>(&self, id: &'a str) -> &'a str { codex_index_id(id).unwrap_or(id) }

    fn is_review(&self, entry: &Entry) -> bool { entry.model == "codex-auto-review" }

    fn enrich(&self, sources: &Sources, sessions: &mut [Session])
    {
        let catalog = CodexMetadata::new(sources, sessions);
        for row in sessions.iter_mut().filter(|row| row.tool == self.tool()) { catalog.enrich(sources, row); }
    }

    fn read(&self, sources: &Sources, _: &Session, id: &str, span: &Span, out: &mut Conversation)
        -> Option<io::Result<bool>>
    {
        Some(codex::read(&sources.codex_file(id)?, span, out))
    }
}

impl SessionProvider for Antigravity
{
    fn tool(&self) -> &'static str { "antigravity" }

    fn prepare(&self, sources: &Sources, sessions: &mut [SessionMeta], _: bool)
    {
        sources.fill_antigravity_metadata(sessions);
    }

    fn enrich(&self, sources: &Sources, sessions: &mut [Session])
    {
        for row in sessions.iter_mut().filter(|row| row.tool == self.tool())
        {
            row.native_id = Some(row.id.clone());
            row.reasoning_effort = antigravity::latest_effort(&sources.antigravity_files(&row.id, &row.sources));
        }
    }

    fn read(&self, sources: &Sources, session: &Session, id: &str, span: &Span, out: &mut Conversation)
        -> Option<io::Result<bool>>
    {
        let paths = sources.antigravity_files(id, &session.sources);
        (!paths.is_empty()).then(|| antigravity::read(&paths, &session.models, span, out))
    }
}

impl SessionProvider for DeepSeek
{
    fn tool(&self) -> &'static str { "dsh" }

    fn prepare(&self, sources: &Sources, sessions: &mut [SessionMeta], _: bool)
    {
        dsh::fill_parents(sources, sessions);
    }

    fn enrich(&self, sources: &Sources, sessions: &mut [Session])
    {
        for row in sessions.iter_mut().filter(|row| row.tool == self.tool())
        {
            row.native_id = Some(row.id.clone());
            row.reasoning_effort = dsh::find(sources, &row.id).as_deref().and_then(dsh::latest_effort);
        }
    }

    fn read(&self, sources: &Sources, _: &Session, id: &str, span: &Span, out: &mut Conversation)
        -> Option<io::Result<bool>>
    {
        Some(dsh::read(&dsh::find(sources, id)?, span, out))
    }
}

pub(crate) struct SessionIndex<'a>
{
    rows: HashMap<(&'a str, &'a str), &'a SessionMeta>,
}

pub(crate) struct Group<'a>
{
    pub tool: &'static str,
    pub id: &'a str,
    pub title: &'a str,
    pub meta: Option<&'a SessionMeta>,
    pub review: bool,
}

impl<'a> SessionIndex<'a>
{
    pub fn new(sessions: &'a [SessionMeta]) -> Self
    {
        let rows = sessions.iter().filter_map(|row| {
            let adapter = for_tool(tool_for(&row.source)?)?;
            Some(((row.source.as_str(), adapter.key(&row.session_id)), row))
        }).collect();
        Self { rows }
    }

    pub fn group(&self, entry: &'a Entry) -> Option<Group<'a>>
    {
        let tool = tool_for(&entry.source)?;
        let adapter = for_tool(tool)?;
        let lookup = |id: &str| self.rows.get(&(entry.source.as_str(), adapter.key(id))).copied();
        let original = entry.session_id.as_deref().unwrap_or("");
        let meta = lookup(original);
        let mut root = meta;
        let mut id = original;
        // Resolve UUIDs to the scanner's rollout key. Only explicit parent links join threads.
        let mut seen = Vec::new();
        while let Some(parent) = root.and_then(|row| row.parent_session_id.as_deref()).filter(|id| !id.is_empty())
        {
            seen.push(id);
            root = lookup(parent);
            id = root.map_or(parent, |row| row.session_id.as_str());
            if seen.contains(&id)
            {
                id = original;
                root = meta;
                break;
            }
        }
        let title = root.or(meta).and_then(|row| row.title.as_deref()).unwrap_or("").trim();
        Some(Group { tool, id, title, meta, review: adapter.is_review(entry) })
    }
}

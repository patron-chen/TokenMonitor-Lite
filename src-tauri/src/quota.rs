use std::{
    fs::{self, File},
    io::{self, BufRead, BufReader, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{atomic::AtomicBool, Arc, Mutex},
    time::{Duration, Instant, SystemTime},
};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{
    app_log::{timestamp, AppLog},
    pricing::Pricing,
    quota_history::{HistoryPreview, QuotaHistory, QuotaKey, Reading, Sample, RETENTION_MS},
    settings::{QuotaSettings, ToolSelection},
    sources::Sources,
};

#[cfg(windows)]
mod antigravity;
mod forecast;
pub(crate) mod reset_forecast;
pub(crate) mod sampler;

#[cfg(all(windows, test))]
mod proxy_tests;

#[cfg(windows)]
const QUOTA_SCRIPT: &str = concat!("$quotaFunctions = {\n", include_str!("../../scripts/windows-http.ps1"), "\n",
    include_str!("quota_windows.ps1"), "\n}\n. $quotaFunctions\nRead-LiteQuotas");
// Parallel 20s HTTP requests plus time for PowerShell startup and teardown.
#[cfg(windows)]
const REMOTE_HELPER_TIMEOUT: Duration = Duration::from_secs(30);

const CODEX_TAIL_BYTES: u64 = 2 * 1024 * 1024;
const CODEX_HISTORY_LIMIT: usize = 1200;

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum QuotaRefresh
{
    IfStale,
    Panel,
    Manual,
    TrayIdle,
    Startup,
}

impl QuotaRefresh
{
    fn trigger(self) -> &'static str
    {
        match self
        {
            Self::IfStale | Self::Panel => "panel",
            Self::Manual => "manual",
            Self::TrayIdle => "tray_idle",
            Self::Startup => "startup",
        }
    }
}

#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Quotas
{
    checked_at: Option<i64>,
    observed_at: i64,
    tools: Vec<ToolQuota>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ToolQuota
{
    tool: &'static str,
    plan: Option<String>,
    #[serde(skip)]
    account: Option<String>,
    #[serde(skip)]
    sync_account: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<&'static str>,
    observed_at: i64,
    windows: Vec<QuotaWindow>,
    balances: Vec<Balance>,
    banked_reset: Option<BankedReset>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct QuotaWindow
{
    group: String,
    minutes: Option<u64>,
    remaining: f64,
    resets_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    forecast_reset_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    forecast: Option<forecast::Forecast>,
}

#[derive(Clone, Serialize)]
struct Balance
{
    currency: &'static str,
    amount: f64,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct BankedReset
{
    available_count: u64,
    expirations: Vec<i64>,
}

impl AppLog
{
    fn codex_online_result(&self, trigger: &str, result: Result<ToolQuota, String>) -> Option<ToolQuota>
    {
        match result
        {
            Ok(row) =>
            {
                self.reading(trigger, "codex", "online", "read", Some(&row));
                Some(row)
            }
            Err(reason) =>
            {
                self.write(format_args!("quota read trigger={trigger} tool=codex source=online result=failed reason={reason}"));
                None
            }
        }
    }

    fn reading(&self, trigger: &str, tool: &str, source: &str, result: &str, quota: Option<&ToolQuota>)
    {
        if let Some(quota) = quota
        {
            // Log only the values used by the panel. A provider row can contain account metadata.
            let windows = Value::Array(quota.windows.iter().map(|window| json!({
                "minutes": window.minutes, "remaining": window.remaining, "resets_at": timestamp(window.resets_at),
            })).collect());
            let now = Utc::now().timestamp_millis();
            self.write(format_args!("quota read trigger={trigger} tool={tool} source={source} result={result} observed_at={} age_ms={} windows={}",
                timestamp(Some(quota.observed_at)), now.saturating_sub(quota.observed_at), windows));
        }
        else
        {
            self.write(format_args!("quota read trigger={trigger} tool={tool} source={source} result={result}"));
        }
    }
}

#[derive(Default)]
pub struct QuotaCache
{
    snapshot: Mutex<Quotas>,
    refreshed: Mutex<Option<(Instant, ToolSelection)>>,
    history: Option<QuotaHistory>,
    log: Arc<AppLog>,
    stopping: AtomicBool,
}

impl QuotaCache
{
    pub fn new(root: &Path, log: Arc<AppLog>) -> Self
    {
        Self { history: Some(QuotaHistory::new(root)), log, ..Self::default() }
    }

    pub fn cached(&self, tools: ToolSelection) -> Option<Quotas>
    {
        let snapshot = self.snapshot.lock().expect("quota snapshot");
        (snapshot.checked_at.is_some() || !snapshot.tools.is_empty()).then(|| snapshot.for_tools(tools))
    }

    pub fn read(&self, sources: &Sources, settings: QuotaSettings, mode: QuotaRefresh) -> Quotas
    {
        let tools = settings.tools;
        let trigger = mode.trigger();
        if !tools.any()
        {
            self.log.write(format_args!("quota refresh trigger={trigger} result=no_enabled_tools"));
            return Quotas::default();
        }
        self.refresh(settings, mode, || std::thread::scope(|scope| {
            // Idle checks use the online reading and cached fallback without walking session logs.
            let read_sessions = tools.codex && mode != QuotaRefresh::TrayIdle;
            let codex = read_sessions.then(|| scope.spawn(|| {
                let cutoff = self.history.as_ref().map(|_| {
                    self.snapshot.lock().expect("quota snapshot").tools.iter()
                        .find(|quota| quota.tool == "codex" && !quota.windows.is_empty())
                        .map_or_else(|| Utc::now().timestamp_millis() - RETENTION_MS, |quota| quota.observed_at)
                });
                codex_quota(&sources.codex_sessions(), cutoff, &self.log, trigger)
            }));
            let providers = if sources.home_override.is_none()
            {
                windows_quota(&sources.codex_auth(), tools, trigger, &self.log)
            }
            else
            {
                self.log.write(format_args!("quota refresh trigger={trigger} live_requests=skipped reason=source_home_override"));
                Providers::default()
            };
            let (codex, history) = codex.map(|reader| reader.join().expect("Codex quota reader")).unwrap_or_default();
            if read_sessions
            {
                if let Some(store) = &self.history { forecast::observe_account(store, sources, Utc::now().timestamp_millis()); }
            }
            (codex, providers, history)
        }))
    }

    pub fn history(&self, key: &QuotaKey) -> Result<HistoryPreview, String>
    {
        self.history.as_ref().ok_or("Quota history is unavailable.")?.preview(key)
            .map_err(|_| "Could not read the local quota history.".into())
    }

    pub fn reset_forecast(&self, key: &QuotaKey, tools: ToolSelection) -> Result<Quotas, String>
    {
        let QuotaKey::Window { tool, group, minutes } = key else { return Err("Expected a forecast window.".into()) };
        if !matches!(minutes, Some(300 | 10_080)) || !matches!(tool.as_str(), "codex" | "antigravity") || !tools.contains(tool)
        {
            return Err("Forecast is unavailable for this window.".into());
        }
        let history = self.history.as_ref().ok_or("Quota history is unavailable.")?;
        // Publish under the same lock as foreground and tray updates so an old estimate cannot reappear.
        let _refresh = self.refreshed.lock().expect("quota refresh");
        let mut snapshot = self.snapshot.lock().expect("quota snapshot");
        let window = snapshot.tools.iter_mut().find(|provider| provider.tool == tool.as_str())
            .and_then(|provider| provider.windows.iter_mut().find(|w| &w.minutes == minutes && &w.group == group))
            .ok_or("This quota window is unavailable.")?;
        let now = Utc::now().timestamp_millis();
        forecast::reset(history, key, window, now).map_err(|_| "Could not save the forecast reset.".to_owned())?;
        snapshot.observed_at = snapshot.observed_at.max(now);
        Ok(snapshot.for_tools(tools))
    }

    fn reprice(&self, prices: &Pricing) -> bool
    {
        let Some(history) = &self.history else { return false };
        let start = Instant::now();
        match forecast::reprice(history, prices)
        {
            Ok(rows) =>
            {
                self.log.write(format_args!("pricing forecast result=updated rows={rows}"));
                self.publish_samples(ToolSelection::default(), "pricing", vec![], start);
                true
            }
            Err(_) =>
            {
                self.log.write(format_args!("pricing forecast result=failed"));
                false
            }
        }
    }

    fn sample_local(&self, sources: &Sources, tools: ToolSelection, trigger: &str, poll_antigravity: bool, prices: &Pricing)
    {
        let start = Instant::now();
        self.log.write(format_args!("quota sample trigger={trigger} result=started codex={} antigravity={}",
            tools.codex, tools.antigravity));
        let Some(history) = &self.history else {
            self.log.write(format_args!("quota sample trigger={trigger} result=skipped reason=no_history_store"));
            return;
        };
        let mut updates = Vec::new();
        // Startup and tray checks already fetch Antigravity. Active sampling can fetch it between checks.
        if tools.antigravity && poll_antigravity
        {
            #[cfg(windows)]
            if sources.home_override.is_some()
            {
                self.log.write(format_args!("quota read trigger={trigger} tool=antigravity source=local_rpc result=skipped reason=source_home_override"));
            }
            else
            {
                if let Some(row) = antigravity::read(&self.log, trigger)
                {
                    updates.push(row);
                }
            }
        }
        let now = Utc::now().timestamp_millis();
        for tool in tools.enabled()
        {
            if tool == "codex"
            {
                self.log.reading(trigger, tool, "local_history", "started", None);
            }
            match forecast::sync(history, sources, tool, now, &self.stopping, prices)
            {
                Ok(Some(row)) =>
                {
                    self.log.reading(trigger, tool, "local_history", "read", Some(&row));
                    updates.push(row);
                }
                Ok(None) if tool == "codex" => self.log.reading(trigger, tool, "local_history", "no_reading", None),
                Ok(None) => (),
                Err(error) =>
                {
                    self.log.reading(trigger, tool, "local_history", "index_failed", None);
                    eprintln!("Could not index {tool} quota usage: {error}");
                }
            }
        }
        self.publish_samples(tools, trigger, updates, start);
    }

    fn publish_samples(&self, tools: ToolSelection, trigger: &str, updates: Vec<ToolQuota>, start: Instant)
    {
        // Serialize publication with foreground refreshes, keeping the full refresh TTL independent.
        let _refresh = self.refreshed.lock().expect("quota refresh");
        let now = Utc::now().timestamp_millis();
        let mut snapshot = self.snapshot.lock().expect("quota snapshot").clone();
        let previous = snapshot.observation_times();
        let mut samples = Vec::new();
        for mut row in updates
        {
            row.samples(&mut samples);
            if let Some(old) = snapshot.tools.iter_mut().find(|old| old.tool == row.tool)
            {
                if !old.windows.is_empty() && old.observed_at >= row.observed_at { continue; }
                row.banked_reset.clone_from(&old.banked_reset);
                *old = row;
            }
            else { snapshot.tools.push(row); }
        }
        if let Some(history) = &self.history
        {
            if history.record(&samples, now).is_err()
            {
                self.log.write(format_args!("quota history trigger={trigger} result=write_failed"));
                eprintln!("Could not save background quota observations.");
            }
            forecast::attach(history, &mut snapshot.tools, tools, now);
        }
        snapshot.observed_at = snapshot.observed_at.max(Utc::now().timestamp_millis());
        let current = snapshot.observation_times();
        *self.snapshot.lock().expect("quota snapshot") = snapshot;
        self.log_publication(trigger, tools, previous, current, start.elapsed());
    }

    fn log_publication(
        &self, trigger: &str, tools: ToolSelection, previous: [Option<i64>; 3], current: [Option<i64>; 3], elapsed: Duration,
    )
    {
        for ((tool, previous), current) in ToolSelection::IDS.into_iter().zip(previous).zip(current)
        {
            if !tools.contains(tool) { continue; }
            let result = match (previous, current)
            {
                (_, None) => "unavailable",
                (None, Some(_)) => "first_reading",
                (Some(old), Some(new)) if new > old => "newer_reading",
                (Some(old), Some(new)) if new < old => "older_timestamp",
                _ => "same_timestamp",
            };
            self.log.write(format_args!("quota publish trigger={trigger} tool={tool} result={result} observed_at={} previous_at={} elapsed_ms={}",
                timestamp(current), timestamp(previous), elapsed.as_millis()));
        }
    }

    pub fn record_banked_reset_panel(
        &self, limits_view: bool, codex_enabled: bool, read_failed: bool, count: Option<u64>, rendered: bool, observed_at: [Option<i64>; 2],
    )
    {
        let view = if limits_view { "limits" } else { "home" };
        let count = count.map_or_else(|| "unavailable".into(), |value| value.to_string());
        let [codex, antigravity] = observed_at;
        self.log.write(format_args!("panel view={view} codex_enabled={codex_enabled} read_failed={read_failed} count={count} rendered={rendered} codex_observed_at={} antigravity_observed_at={}",
            timestamp(codex), timestamp(antigravity)));
    }

    fn refresh(
        &self, settings: QuotaSettings, mode: QuotaRefresh,
        collect: impl FnOnce() -> (Option<ToolQuota>, Providers, Vec<Sample>),
    ) -> Quotas
    {
        let start = Instant::now();
        let trigger = mode.trigger();
        let tools = settings.tools;
        let reuse_cache = matches!(mode, QuotaRefresh::IfStale | QuotaRefresh::Startup);
        let lock = ||
        {
            let queued = Instant::now();
            let guard = self.refreshed.lock().expect("quota refresh");
            self.log.write(format_args!("refresh force={} codex_enabled={} trigger={trigger} antigravity_enabled={} dsh_enabled={} queue_ms={}",
                !reuse_cache, tools.codex, tools.antigravity, tools.dsh, queued.elapsed().as_millis()));
            guard
        };
        let (mut refreshed, readings) = if mode == QuotaRefresh::Manual
        {
            // A click can arrive while the panel's automatic requests are still in flight.
            let readings = collect();
            (lock(), readings)
        }
        else
        {
            let refreshed = lock();
            let ttl = Duration::from_secs(u64::from(settings.refresh_minutes) * 60);
            if reuse_cache && refreshed.is_some_and(|(at, prior)| prior == tools && at.elapsed() < ttl)
            {
                self.log.write(format_args!("refresh result=cache_hit"));
                return self.cached(tools).unwrap_or_default();
            }
            (refreshed, collect())
        };
        let (codex, providers, mut samples) = readings;
        let observed_at = Utc::now().timestamp_millis();
        let mut snapshot = self.snapshot.lock().expect("quota snapshot").clone();
        let previous = snapshot.observation_times();
        let bank_source = snapshot.merge(codex, providers, observed_at, &mut samples);
        if let Some(history) = &self.history
        {
            if history.record(&samples, observed_at).is_err()
            {
                self.log.write(format_args!("quota history trigger={trigger} result=write_failed"));
                eprintln!("Could not save the local quota history.");
            }
            forecast::attach(history, &mut snapshot.tools, settings.tools, observed_at);
        }
        *refreshed = Some((Instant::now(), settings.tools));
        let result = snapshot.for_tools(settings.tools);
        *self.snapshot.lock().expect("quota snapshot") = snapshot;
        self.log_publication(trigger, tools, previous, result.observation_times(), start.elapsed());
        if settings.tools.codex
        {
            let bank = result.tools.iter().find(|row| row.tool == "codex").and_then(|row| row.banked_reset.as_ref());
            let count = bank.map_or_else(|| "unavailable".into(), |bank| bank.available_count.to_string());
            let expirations = bank.map_or(0, |bank| bank.expirations.len());
            self.log.write(format_args!("quota source={bank_source} count={count} future_expirations={expirations} elapsed_ms={}", start.elapsed().as_millis()));
        }
        result
    }
}

impl Quotas
{
    pub(crate) fn shared_readings(&self) -> Vec<crate::sync::data::SharedQuota>
    {
        use crate::sync::data::{label, SharedBalance, SharedBank, SharedQuota, SharedWindow};
        self.tools.iter().map(|row| SharedQuota {
            tool: row.tool.into(), account: row.sync_account.clone(), observed_at: row.observed_at,
            plan: row.plan.as_deref().map(|name| label(name, 160)).filter(|name| !name.is_empty()),
            windows: row.windows.iter().take(128).map(|window| SharedWindow {
                group: label(&window.group, 160),
                minutes: window.minutes, remaining: window.remaining, resets_at: window.resets_at,
            }).collect(),
            balances: row.balances.iter().take(32).map(|balance| SharedBalance {
                currency: balance.currency.into(), amount: balance.amount,
            }).collect(),
            banked_reset: row.banked_reset.as_ref().map(|bank| SharedBank {
                available_count: bank.available_count, expirations: bank.expirations.iter().take(512).copied().collect(),
            }),
        }).collect()
    }

    fn observation_times(&self) -> [Option<i64>; 3]
    {
        ToolSelection::IDS.map(|tool| self.tools.iter()
            .find(|row| row.tool == tool && (!row.windows.is_empty() || !row.balances.is_empty()))
            .map(|row| row.observed_at))
    }

    fn for_tools(&self, tools: ToolSelection) -> Self
    {
        let mut result = self.clone();
        result.tools.retain(|quota| tools.contains(quota.tool));
        result
    }

    fn merge(&mut self, codex: Option<ToolQuota>, providers: Providers, now: i64, samples: &mut Vec<Sample>) -> &'static str
    {
        self.checked_at = Some(now);
        let previous = |tool| self.tools.iter().find(|quota| quota.tool == tool).cloned();
        let previous_codex = previous("codex");
        let codex = providers.codex.usage.or(codex);
        let antigravity = providers.antigravity;
        let deepseek = deepseek_quota(&providers.deepseek, now);
        let bank = providers.codex.reset;
        // Only successful numeric observations enter the history, before fallback to cached rows.
        for quota in [&codex, &antigravity, &deepseek].into_iter().flatten() { quota.samples(samples); }
        if antigravity.is_some() || deepseek.is_some() || codex.is_some() || bank.is_some()
        {
            self.observed_at = now;
        }
        let previous_bank = previous_codex.as_ref().and_then(|quota| quota.banked_reset.as_ref());
        let bank_source = if bank.is_some() { "response" } else if previous_bank.is_some() { "previous" } else { "none" };
        let bank = bank.or_else(|| previous_bank.cloned());
        let newest = |fresh: Option<ToolQuota>, prior: Option<ToolQuota>| match (fresh, prior)
        {
            (Some(new), Some(old)) if !old.windows.is_empty() && old.observed_at > new.observed_at => Some(old),
            (new, old) => new.or(old),
        };
        let codex = add_banked_reset(newest(codex, previous_codex), bank, now);
        self.tools = [newest(antigravity, previous("antigravity")), codex,
            deepseek.or_else(|| previous("dsh"))].into_iter().flatten().collect();
        bank_source
    }
}

impl ToolQuota
{
    fn samples(&self, output: &mut Vec<Sample>)
    {
        output.extend(self.windows.iter().map(|window| Sample {
            key: QuotaKey::Window { tool: self.tool.into(), group: window.group.clone(), minutes: window.minutes },
            reading: Reading { at: self.observed_at, value: window.remaining, reset_at: window.resets_at },
            plan: self.plan.clone(), account: self.account.clone(),
        }));
        output.extend(self.balances.iter().map(|balance| Sample {
            key: QuotaKey::Balance { tool: self.tool.into(), currency: balance.currency.into() },
            reading: Reading { at: self.observed_at, value: balance.amount, reset_at: None },
            plan: None, account: None,
        }));
    }
}

fn rollout_candidates(path: &Path, depth: u8, files: &mut Vec<(SystemTime, PathBuf)>, errors: &mut usize)
{
    let entries = match fs::read_dir(path)
    {
        Ok(entries) => entries,
        Err(_) =>
        {
            *errors += 1;
            return;
        }
    };
    for entry in entries.filter_map(Result::ok)
    {
        let file = entry.path();
        let Ok(kind) = entry.file_type() else { continue };
        if kind.is_dir() && depth > 0
        {
            rollout_candidates(&file, depth - 1, files, errors);
        }
        else if kind.is_file() && file.extension().is_some_and(|ext| ext == "jsonl")
            && entry.file_name().to_string_lossy().starts_with("rollout-")
        {
            if let Ok(updated) = entry.metadata().and_then(|meta| meta.modified()) { files.push((updated, file)); }
        }
    }
}

fn codex_quota(root: &Path, history_after: Option<i64>, log: &AppLog, trigger: &str) -> (Option<ToolQuota>, Vec<Sample>)
{
    let start = Instant::now();
    log.reading(trigger, "codex", "session_logs", "started", None);
    let mut files = Vec::new();
    let mut directory_errors = 0;
    rollout_candidates(root, 3, &mut files, &mut directory_errors);
    files.sort_unstable_by(|a, b| b.0.cmp(&a.0));
    let mut history = Vec::new();
    let mut read_errors = 0;
    let files_checked = files.len().min(8);
    let latest = files.iter().take(files_checked).filter_map(|(_, path)| {
        let mut minute = None;
        let result = read_codex_tail(path, |quota| {
            let bucket = quota.observed_at / 60_000;
            // Recover samples written between refreshes from the existing bounded log reads.
            if history_after.is_some_and(|after| quota.observed_at > after)
                && history.len() < CODEX_HISTORY_LIMIT && minute != Some(bucket)
            {
                quota.samples(&mut history);
                minute = Some(bucket);
            }
        });
        if result.is_err() { read_errors += 1; }
        result.ok().flatten()
    }).max_by_key(|row| row.observed_at);
    log.write(format_args!("quota scan trigger={trigger} tool=codex files_found={} files_checked={files_checked} directory_errors={directory_errors} read_errors={read_errors} elapsed_ms={}",
        files.len(), start.elapsed().as_millis()));
    let status = if latest.is_some() { "read" } else { "no_reading" };
    log.reading(trigger, "codex", "session_logs", status, latest.as_ref());
    (latest, history)
}

fn read_codex_tail(path: &Path, mut observe: impl FnMut(&ToolQuota)) -> io::Result<Option<ToolQuota>>
{
    let file = File::open(path)?;
    let start = file.metadata()?.len().saturating_sub(CODEX_TAIL_BYTES);
    let mut reader = BufReader::new(file);
    let mut line = Vec::new();
    if start > 0
    {
        reader.seek(SeekFrom::Start(start - 1))?;
        reader.read_until(b'\n', &mut line)?;
    }
    let mut latest = None;
    loop
    {
        line.clear();
        if reader.read_until(b'\n', &mut line)? == 0 { break; }
        if !line.windows(b"\"rate_limits\"".len()).any(|part| part == b"\"rate_limits\"") { continue; }
        let Ok(value) = serde_json::from_slice::<Value>(&line) else { continue };
        if let Some(quota) = parse_codex(&value)
        {
            observe(&quota);
            latest = Some(quota);
        }
    }
    Ok(latest)
}

fn parse_codex(value: &Value) -> Option<ToolQuota>
{
    let payload = &value["payload"];
    if value["type"] != "event_msg" || payload["type"] != "token_count" { return None; }
    let limits = &payload["rate_limits"];
    if limits["limit_id"].as_str().is_some_and(|id| id != "codex") { return None; }
    let observed_at = reset_time(&value["timestamp"])?;
    let mut windows: Vec<_> = ["primary", "secondary"].into_iter().filter_map(|key| {
        let window = &limits[key];
        Some(QuotaWindow {
            group: String::new(), minutes: window["window_minutes"].as_u64(),
            remaining: (100.0 - window["used_percent"].as_f64()?).clamp(0.0, 100.0),
            resets_at: reset_time(&window["resets_at"]), forecast_reset_at: None, forecast: None,
        })
    }).collect();
    windows.sort_by_key(|window| window.minutes);
    (!windows.is_empty()).then_some(ToolQuota {
        tool: "codex", plan: codex_plan(&limits["plan_type"]), account: account_tag(limits["account_id"].as_str()),
        sync_account: sync_account("codex", limits["account_id"].as_str()),
        source: None, observed_at, windows, balances: vec![], banked_reset: None,
    })
}

fn codex_plan(value: &Value) -> Option<String>
{
    value.as_str().filter(|name| !name.is_empty()).map(|name| match name
    {
        "prolite" => "Pro 100",
        "pro" => "Pro 200",
        "promax" => "Pro 500",
        "plus" => "Plus",
        "free" => "Free",
        other => other,
    }.to_owned())
}

#[cfg(windows)]
fn parse_online_codex(value: &Value, observed_at: i64) -> Option<ToolQuota>
{
    let mut windows: Vec<_> = ["primary_window", "secondary_window"].into_iter().filter_map(|key| {
        let window = &value["rate_limit"][key];
        let seconds = window["limit_window_seconds"].as_u64()?;
        // The weekly window can appear first when the service only reports one window.
        if !matches!(seconds, 18_000 | 604_800) { return None; }
        Some(QuotaWindow {
            group: String::new(), minutes: Some(seconds / 60),
            remaining: (100.0 - window["used_percent"].as_f64()?).clamp(0.0, 100.0),
            resets_at: reset_time(&window["reset_at"]), forecast_reset_at: None, forecast: None,
        })
    }).collect();
    windows.sort_by_key(|window| window.minutes);
    (!windows.is_empty()).then_some(ToolQuota {
        tool: "codex", plan: codex_plan(&value["plan_type"]), account: account_tag(value["account_id"].as_str()),
        sync_account: sync_account("codex", value["account_id"].as_str()),
        source: Some("online"), observed_at, windows, balances: vec![], banked_reset: None,
    })
}

fn add_banked_reset(codex: Option<ToolQuota>, banked_reset: Option<BankedReset>, now: i64) -> Option<ToolQuota>
{
    let Some(banked_reset) = banked_reset else { return codex };
    let mut quota = codex.unwrap_or_else(|| ToolQuota {
        tool: "codex", plan: None, account: None, sync_account: None, source: None,
        observed_at: now, windows: vec![], balances: vec![], banked_reset: None,
    });
    quota.banked_reset = Some(banked_reset);
    Some(quota)
}

fn parse_banked_reset(value: &Value, now: i64) -> Option<BankedReset>
{
    let count = &value["available_count"];
    let available_count = count.as_u64().or_else(|| count.as_str()?.parse().ok())?;
    let mut expirations: Vec<_> = array(&value["credits"]).iter().filter_map(|credit| {
        credit["status"].as_str()?.eq_ignore_ascii_case("available")
            .then(|| reset_time(&credit["expires_at"])).flatten().filter(|expiry| *expiry > now)
    }).collect();
    expirations.sort_unstable();
    Some(BankedReset { available_count, expirations })
}

#[derive(Default)]
struct CodexOnline
{
    usage: Option<ToolQuota>,
    reset: Option<BankedReset>,
}

#[derive(Default)]
struct Providers
{
    antigravity: Option<ToolQuota>,
    codex: CodexOnline,
    deepseek: Value,
}

fn array(value: &Value) -> &[Value]
{
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}

fn reset_time(value: &Value) -> Option<i64>
{
    if let Some(value) = value.as_i64()
    {
        return (value > 0).then(|| if value >= 1_000_000_000_000 { value } else { value * 1000 });
    }
    let value = value.as_str()?;
    DateTime::parse_from_rfc3339(value).ok().map(|time| time.timestamp_millis())
}

fn window_minutes(bucket: &Value) -> Option<u64>
{
    for name in ["window", "bucketId", "displayName"].into_iter().filter_map(|key| bucket[key].as_str())
    {
        let name = name.trim().to_ascii_lowercase().replace('_', "-");
        let name = name.strip_suffix(" limit").unwrap_or(&name);
        if name == "weekly" || name.ends_with("-weekly") { return Some(10_080); }
        if ["session", "5h", "5-hour", "five hour", "five-hour"].iter()
            .any(|alias| name == *alias || name.strip_suffix(alias).is_some_and(|prefix| prefix.ends_with('-')))
        {
            return Some(300);
        }
    }
    None
}

fn percent(fraction: f64) -> f64 { (fraction * 100.0).clamp(0.0, 100.0) }

fn account_tag(id: Option<&str>) -> Option<String>
{
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    id.map(str::trim).filter(|id| !id.is_empty())?.hash(&mut hasher);
    Some(format!("{:016x}", hasher.finish()))
}

fn sync_account(tool: &str, id: Option<&str>) -> Option<String>
{
    let id = id.map(str::trim).filter(|id| !id.is_empty())?;
    Some(crate::sync::data::digest(&format!("token-monitor-lite\0{tool}\0{id}")))
}

fn antigravity_quota(summary: &Value, configs: &Value, observed_at: i64) -> Option<ToolQuota>
{
    let summary = [&summary["response"], &summary["summary"], summary].into_iter()
        .find(|value| value.is_object()).unwrap_or(summary);
    let mut windows = Vec::new();
    for group in array(&summary["groups"])
    {
        let label = group["displayName"].as_str().unwrap_or("Quota").trim();
        let lower = label.to_ascii_lowercase();
        let label = match lower.as_str()
        {
            "gemini models" => "Gemini",
            _ if lower.contains("claude") || lower.contains("gpt") => "Claude/GPT",
            _ => label,
        };
        for bucket in array(&group["buckets"])
        {
            if bucket["disabled"] == true { continue; }
            let remaining = &bucket["remaining"];
            let fraction = bucket["remainingFraction"].as_f64()
                .or_else(|| remaining["remainingFraction"].as_f64())
                .or_else(|| (remaining["case"] == "remainingFraction").then(|| remaining["value"].as_f64()).flatten());
            if let (Some(fraction), Some(minutes)) = (fraction, window_minutes(bucket))
            {
                windows.push(QuotaWindow { group: label.to_owned(), minutes: Some(minutes),
                    remaining: percent(fraction), resets_at: reset_time(&bucket["resetTime"]), forecast_reset_at: None, forecast: None });
            }
        }
    }
    if windows.is_empty()
    {
        for cfg in array(configs)
        {
            let Some(id) = cfg["modelOrAlias"]["model"].as_str() else { continue };
            // Legacy model lists also advertise retired placeholders outside the active quota pools.
            if matches!(id, "" | "MODEL_CHAT_20706" | "MODEL_CHAT_23310" | "MODEL_GOOGLE_GEMINI_2_5_FLASH"
                | "MODEL_GOOGLE_GEMINI_2_5_FLASH_THINKING" | "MODEL_GOOGLE_GEMINI_2_5_FLASH_LITE"
                | "MODEL_GOOGLE_GEMINI_2_5_PRO" | "MODEL_PLACEHOLDER_M19" | "MODEL_PLACEHOLDER_M9" | "MODEL_PLACEHOLDER_M12")
            {
                continue;
            }
            let label = cfg["label"].as_str().unwrap_or(id);
            let family = format!("{label} {id}").to_ascii_lowercase();
            let group = if family.contains("argon") { "Gemini 4 Argon" }
                else if family.contains("gemini") && family.contains("flash") { "Gemini Flash" }
                else if family.contains("gemini") { "Gemini Pro" }
                else { "Claude/GPT" };
            let quota = &cfg["quotaInfo"];
            let Some(fraction) = quota["remainingFraction"].as_f64() else { continue };
            let value = QuotaWindow { group: group.to_owned(), minutes: None, remaining: percent(fraction),
                resets_at: reset_time(&quota["resetTime"]), forecast_reset_at: None, forecast: None };
            if let Some(existing) = windows.iter_mut().find(|window| window.group == group)
            {
                if value.remaining < existing.remaining { *existing = value; }
            }
            else { windows.push(value); }
        }
    }
    windows.sort_by_key(|window| {
        let rank = if window.group.contains("Argon") { 1 } else if window.group == "Claude/GPT" { 2 } else { 0 };
        (rank, window.minutes)
    });
    (!windows.is_empty()).then_some(ToolQuota {
        tool: "antigravity", plan: None, account: None, sync_account: None, source: None,
        observed_at, windows, balances: vec![], banked_reset: None,
    })
}

fn deepseek_quota(data: &Value, observed_at: i64) -> Option<ToolQuota>
{
    let balances: Vec<_> = array(&data["balance_infos"]).iter().filter_map(|record| {
        let currency = match record["currency"].as_str()? { "USD" => "USD", "CNY" => "CNY", _ => return None };
        let amount: f64 = record["total_balance"].as_str()?.parse().ok()?;
        amount.is_finite().then_some(Balance { currency, amount })
    }).collect();
    (!balances.is_empty()).then_some(ToolQuota {
        tool: "dsh", plan: None, account: None, sync_account: None, source: None,
        observed_at, windows: vec![], balances, banked_reset: None,
    })
}

#[cfg(windows)]
fn online_codex_quota(codex_auth: &Path, trigger: &str, log: &AppLog) -> CodexOnline
{
    log.reading(trigger, "codex", "online", "started", None);
    let response = powershell_json::<Value>(QUOTA_SCRIPT, &[
        ("TOKEN_MONITOR_LITE_CODEX_AUTH", codex_auth.as_os_str()),
        ("TOKEN_MONITOR_LITE_QUOTA_TOOLS", "codex".as_ref()),
        ("TOKEN_MONITOR_LITE_QUOTA_TRIGGER", trigger.as_ref()),
    ], REMOTE_HELPER_TIMEOUT, log);
    let (usage, reset) = match response
    {
        Ok(response) =>
        {
            let codex = &response["codex"];
            let usage = &codex["usage"];
            let now = Utc::now().timestamp_millis();
            let usage = match usage["error"].as_str()
            {
                Some(reason) => Err(reason.into()),
                None => parse_online_codex(usage, usage["observed_at"].as_i64().unwrap_or(now))
                    .ok_or_else(|| "no_usable_windows".into()),
            };
            (usage, parse_banked_reset(&codex["reset"], now))
        }
        Err(reason) => (Err(reason), None),
    };
    CodexOnline { usage: log.codex_online_result(trigger, usage), reset }
}

#[cfg(windows)]
fn windows_quota(codex_auth: &Path, tools: ToolSelection, trigger: &str, log: &AppLog) -> Providers
{
    std::thread::scope(|scope| {
        let codex = tools.codex.then(|| scope.spawn(|| online_codex_quota(codex_auth, trigger, log)));
        let local = tools.antigravity.then(|| scope.spawn(|| antigravity::read(log, trigger)));
        let read_balance = tools.dsh && ["DEEPSEEK_API_KEY", "DEEPSEEK_KEY"].iter()
            .any(|name| std::env::var_os(name).is_some_and(|key| !key.is_empty()));
        if tools.dsh && !read_balance
        {
            log.write(format_args!("quota read trigger={trigger} tool=dsh source=api result=skipped reason=no_api_key"));
        }
        // Give DeepSeek its own helper and deadline so it cannot discard a Codex result.
        let deepseek = if read_balance
        {
            powershell_json::<Value>(QUOTA_SCRIPT, &[("TOKEN_MONITOR_LITE_QUOTA_TOOLS", "dsh".as_ref())],
                REMOTE_HELPER_TIMEOUT, log).map(|mut response| response["deepseek"].take()).unwrap_or_else(|reason| {
                log.write(format_args!("quota helper tool=dsh failure={reason}"));
                Value::Null
            })
        }
        else { Value::Null };
        Providers {
            antigravity: local.and_then(|worker| worker.join().expect("Antigravity quota reader")),
            codex: codex.map(|worker| worker.join().expect("Codex quota reader")).unwrap_or_default(),
            deepseek,
        }
    })
}

#[cfg(windows)]
pub(super) fn powershell_json<T: serde::de::DeserializeOwned + Send>(
    script: &str, vars: &[(&str, &std::ffi::OsStr)], timeout: Duration, log: &AppLog,
) -> Result<T, String>
{
    use std::{process::Stdio, thread};
    let mut child = crate::network::start_powershell(script, vars, Stdio::null(), Stdio::piped()).ok_or("spawn_failed")?;
    let stdout = child.stdout.take().expect("piped quota response");
    let stderr = child.stderr.take().expect("piped quota diagnostics");
    thread::scope(|scope| {
        let reader = scope.spawn(move || serde_json::from_reader(BufReader::new(stdout)));
        scope.spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok)
            {
                // Untagged PowerShell errors can contain paths or script text.
                if let Some(message) = line.strip_prefix("lite-log ")
                {
                    log.write(format_args!("{message}"));
                }
            }
        });
        let deadline = Instant::now() + timeout;
        loop
        {
            match child.try_wait()
            {
                Ok(Some(status)) if status.success() => break,
                Ok(Some(status)) =>
                {
                    return Err(format!("exit code={}", status.code().unwrap_or(-1)));
                }
                Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(50)),
                state =>
                {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(match state
                    {
                        Err(error) => format!("wait_failed os_code={}", error.raw_os_error().unwrap_or(-1)),
                        _ => format!("timeout limit_ms={}", timeout.as_millis()),
                    });
                }
            }
        }
        reader.join().expect("quota response reader").map_err(|err| {
            format!("invalid_json line={} column={}", err.line(), err.column())
        })
    })
}

#[cfg(not(windows))]
fn windows_quota(_: &Path, _: ToolSelection, _: &str, _: &AppLog) -> Providers { Providers::default() }

#[cfg(test)]
mod tests
{
    use crate::app_log::LOG_FILE;
    use super::*;
    use serde_json::json;

    #[test]
    fn banked_reset_preserves_zero_and_sorts_only_future_available_expirations()
    {
        let now = reset_time(&json!("2026-11-20T00:00:00Z")).unwrap();
        let bank = parse_banked_reset(&json!({"available_count": 2, "credits": [
            {"status": "available", "expires_at": "2026-12-04T12:00:00Z"},
            {"status": "redeemed", "expires_at": "2026-11-29T12:00:00Z"},
            {"status": "available", "expires_at": "2026-11-25T12:00:00Z"},
            {"status": "available", "expires_at": "2026-11-01T12:00:00Z"}
        ]}), now);
        let quota = add_banked_reset(None, bank, now).unwrap();
        let reset = quota.banked_reset.unwrap();
        assert_eq!(reset.available_count, 2);
        assert_eq!(reset.expirations, ["2026-11-25T12:00:00Z", "2026-12-04T12:00:00Z"]
            .map(|date| reset_time(&json!(date)).unwrap()));
        assert_eq!(parse_banked_reset(&json!({"available_count":0}), now).unwrap().available_count, 0);
        assert!(parse_banked_reset(&json!({}), now).is_none());
    }

    #[test]
    fn cached_limits_are_readable_during_refresh_and_preserve_failed_sources()
    {
        let root = std::env::temp_dir().join(format!("token-monitor-banked-cache-{}", std::process::id()));
        let log = root.join("logs").join(LOG_FILE);
        let cache = QuotaCache { log: Arc::new(AppLog::new(&root)), ..QuotaCache::default() };
        let settings = QuotaSettings::default();
        assert!(cache.cached(settings.tools).is_none());
        let codex = |used, timestamp| parse_codex(&json!({
            "type":"event_msg","timestamp":timestamp,"payload":{"type":"token_count",
                "rate_limits":{"primary":{"used_percent":used,"window_minutes":10080}}
            }
        }));
        cache.refresh(settings, QuotaRefresh::Panel, || (codex(25, "2026-11-20T00:00:00Z"), Providers {
            codex: CodexOnline { reset: Some(BankedReset { available_count: 2, expirations: vec![] }), ..CodexOnline::default() },
            deepseek: json!({"balance_infos":[{"currency":"USD","total_balance":"5"}]}),
            ..Providers::default()
        }, vec![]));
        let refreshed = cache.refresh(settings, QuotaRefresh::Panel, || {
            assert!(cache.snapshot.try_lock().is_ok());
            assert_eq!(cache.cached(settings.tools).unwrap().tools[0].windows[0].remaining, 75.0);
            (codex(30, "2026-11-20T00:01:00Z"), Providers::default(), vec![])
        });
        assert_eq!(refreshed.tools[0].windows[0].remaining, 70.0);
        assert_eq!(refreshed.tools[0].banked_reset.as_ref().unwrap().available_count, 2);
        assert_eq!(refreshed.tools[1].balances[0].amount, 5.0);
        let refreshed = cache.refresh(settings, QuotaRefresh::Panel, || (None, Providers {
            codex: CodexOnline { reset: Some(BankedReset { available_count: 0, expirations: vec![] }), ..CodexOnline::default() },
            ..Providers::default()
        }, vec![]));
        assert_eq!(refreshed.tools[0].windows[0].remaining, 70.0);
        assert_eq!(refreshed.tools[0].banked_reset.as_ref().unwrap().available_count, 0);
        let without_codex = QuotaSettings { tools: ToolSelection { codex: false, ..settings.tools }, ..settings };
        let just_balance = cache.refresh(without_codex, QuotaRefresh::IfStale, || (None, Providers::default(), vec![]));
        assert!(just_balance.checked_at.is_some());
        assert_eq!(just_balance.tools.iter().map(|tool| tool.tool).collect::<Vec<_>>(), ["dsh"]);
        assert_eq!(cache.cached(settings.tools).unwrap().tools.len(), 2);
        assert_eq!(cache.refresh(without_codex, QuotaRefresh::IfStale, || panic!("fresh selection was rescanned")).tools.len(), 1);
        let trace = fs::read_to_string(&log).unwrap();
        fs::remove_file(log).unwrap();
        fs::remove_dir(root.join("logs")).unwrap();
        fs::remove_dir(root).unwrap();
        for expected in ["source=response count=2", "source=previous count=2", "source=response count=0",
            "codex_enabled=false", "result=cache_hit",
            "trigger=panel tool=codex result=first_reading observed_at=2026-11-20T00:00:00.000Z",
            "trigger=panel tool=codex result=newer_reading observed_at=2026-11-20T00:01:00.000Z",
            "trigger=panel tool=codex result=same_timestamp observed_at=2026-11-20T00:01:00.000Z"]
        {
            assert!(trace.contains(expected));
        }
    }

    #[test]
    fn codex_logging_distinguishes_missing_logs_and_old_observations()
    {
        let root = std::env::temp_dir().join(format!("token-monitor-quota-log-{}", std::process::id()));
        let sources = Sources::from_home(Some(root.clone()));
        let sessions = sources.codex_sessions();
        let cache = QuotaCache::new(&root, Arc::new(AppLog::new(&root)));
        let tools = ToolSelection { codex: true, antigravity: false, dsh: false };
        let settings = QuotaSettings { tools, ..QuotaSettings::default() };
        assert!(cache.read(&sources, settings, QuotaRefresh::Panel).tools.is_empty());

        let at = Utc::now().timestamp_millis() - 3_600_000;
        let resets_at = at + 7 * 24 * 3_600_000;
        fs::create_dir_all(&sessions).unwrap();
        let rollout = sessions.join("rollout-quota-log.jsonl");
        let event = json!({
            "type":"event_msg", "timestamp":at, "payload":{"type":"token_count","rate_limits":{
                "limit_id":"codex", "account_id":"quota-test-account",
                "primary":{"window_minutes":10080,"used_percent":25,"resets_at":resets_at}
            }}
        });
        fs::write(&rollout, format!("{event}\r\n")).unwrap();
        let cache = QuotaCache::new(&root, cache.log.clone());
        let snapshot = cache.read(&sources, settings, QuotaRefresh::Startup);
        assert_eq!(snapshot.tools[0].observed_at, at);
        cache.record_banked_reset_panel(true, true, false, None, false, [Some(at), None]);

        let log = root.join("logs").join(LOG_FILE);
        let trace = fs::read_to_string(&log).unwrap();
        for expected in ["startup version=", "directory_errors=1 read_errors=0",
            "trigger=panel tool=codex source=session_logs result=no_reading",
            "trigger=startup tool=codex source=session_logs result=read",
            "trigger=startup live_requests=skipped reason=source_home_override",
            "trigger=startup tool=codex result=first_reading", "\"remaining\":75.0",
            "panel view=limits"]
        {
            assert!(trace.contains(expected), "{expected:?} missing from {trace}");
        }
        assert!(trace.contains(&format!("codex_observed_at={}", timestamp(Some(at)))));
        assert!(!trace.contains("quota-test-account"));
        fs::remove_file(rollout).unwrap();
        fs::remove_file(log).unwrap();
        fs::remove_file(root.join("quota-history.sqlite")).unwrap();
        fs::remove_dir(sessions).unwrap();
        fs::remove_dir(sources.codex_root()).unwrap();
        fs::remove_dir(root.join("logs")).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn manual_refresh_starts_during_a_panel_read_and_uses_live_limits()
    {
        let cache = QuotaCache::default();
        let settings = QuotaSettings::default();
        let now = Utc::now().timestamp_millis();
        let local = parse_codex(&json!({
            "timestamp":now-60_000, "type":"event_msg", "payload":{"type":"token_count",
                "rate_limits":{"primary":{"window_minutes":300,"used_percent":10}}}
        }));
        cache.refresh(settings, QuotaRefresh::Panel, || (local.clone(), Providers::default(), vec![]));
        let live = parse_online_codex(&json!({"rate_limit":{
            "primary_window":{"limit_window_seconds":18000,"used_percent":100},
            "secondary_window":{"limit_window_seconds":604800,"used_percent":40}
        }}), now).unwrap();
        let (started, receiver) = std::sync::mpsc::channel();
        let snapshot = std::thread::scope(|scope| {
            let in_flight = cache.refreshed.lock().unwrap();
            let manual = scope.spawn(|| cache.refresh(settings, QuotaRefresh::Manual, || {
                started.send(()).unwrap();
                (local.clone(), Providers {
                    codex: CodexOnline { usage: Some(live), reset: Some(BankedReset { available_count: 2, expirations: vec![] }) },
                    deepseek: json!({"balance_infos":[{"currency":"USD","total_balance":"3.50"}]}),
                    ..Providers::default()
                }, vec![])
            }));
            let dispatched = receiver.recv_timeout(Duration::from_secs(3));
            drop(in_flight);
            dispatched.expect("a manual click must start fetching before the previous panel read completes");
            manual.join().unwrap()
        });
        let codex = &snapshot.tools[0];
        assert_eq!(codex.source, Some("online"));
        assert_eq!(codex.windows.iter().map(|w| (w.minutes, w.remaining)).collect::<Vec<_>>(),
            [(Some(300), 0.0), (Some(10_080), 60.0)]);
        assert_eq!(codex.banked_reset.as_ref().unwrap().available_count, 2);
        assert_eq!(snapshot.tools[1].balances[0].amount, 3.5);

        let fallback = cache.refresh(settings, QuotaRefresh::Manual, || (local, Providers::default(), vec![]));
        assert_eq!(fallback.tools[0].observed_at, now);
        assert_eq!(fallback.tools[0].windows[0].remaining, 0.0);
        assert_eq!(fallback.tools[1].balances[0].amount, 3.5);
    }

    #[cfg(windows)]
    #[test]
    fn startup_codex_publishes_both_readings_and_seeds_the_panel_cache()
    {
        let cache = QuotaCache::default();
        let tools = ToolSelection { codex: true, antigravity: false, dsh: false };
        let settings = QuotaSettings { tools, ..QuotaSettings::default() };
        let now = Utc::now().timestamp_millis();
        let online = parse_online_codex(&json!({
            "plan_type":"plus","rate_limit":{
                "primary_window":{"limit_window_seconds":604800,"used_percent":25,"reset_at":1_800_000_000},
                "secondary_window":{"limit_window_seconds":18000,"used_percent":100,"reset_at":1_799_500_000}
            }
        }), now).unwrap();
        let startup = cache.refresh(settings, QuotaRefresh::Startup, || (None, Providers {
            codex: CodexOnline { usage: Some(online), reset: Some(BankedReset { available_count: 2, expirations: vec![] }) },
            ..Providers::default()
        }, vec![]));
        let cached = cache.refresh(settings, QuotaRefresh::IfStale, || panic!("the panel refetched startup quotas"));
        assert_eq!(cached.checked_at, startup.checked_at);
        assert!(cached.checked_at.is_some());
        let quota = &cached.tools[0];
        assert_eq!(quota.source, Some("online"));
        assert_eq!(quota.observed_at, now);
        assert_eq!((quota.windows[0].minutes, quota.windows[0].remaining), (Some(300), 0.0));
        assert_eq!((quota.windows[1].minutes, quota.windows[1].remaining), (Some(10_080), 75.0));
        assert_eq!(quota.windows[1].resets_at, Some(1_800_000_000_000));
        assert_eq!(quota.banked_reset.as_ref().unwrap().available_count, 2);
        assert!(parse_online_codex(&json!({"rate_limit":null}), now).is_none());

        let local = parse_codex(&json!({
            "timestamp":now-1_000,"type":"event_msg","payload":{"type":"token_count",
            "rate_limits":{"primary":{"window_minutes":10080,"used_percent":85}}}
        }));
        let panel = cache.refresh(settings, QuotaRefresh::Panel, || (local, Providers::default(), vec![]));
        assert_eq!(panel.tools[0].source, Some("online"));
        assert_eq!(panel.tools[0].windows.len(), 2);
    }

    #[test]
    fn quota_windows_keep_zero_and_hide_unavailable_amounts()
    {
        let codex = parse_codex(&json!({
            "type":"event_msg", "timestamp":"2026-11-20T00:00:00Z",
            "payload":{"type":"token_count","rate_limits":{
                "limit_id":"codex", "primary":{"used_percent":100,"window_minutes":10080,"resets_at":1795219200},
                "secondary":null,"plan_type":"prolite"
            }}
        })).unwrap();
        assert_eq!(codex.plan.as_deref(), Some("Pro 100"));
        assert_eq!(codex.windows[0].remaining, 0.0);
        assert_eq!(codex.windows[0].resets_at, Some(1_795_219_200_000));
        let ag = antigravity_quota(&json!({"response":{"groups":[{"displayName":"Gemini 4 Argon","buckets":[
                {"window":"WEEKLY","remaining":{"case":"remainingFraction","value":0.51},"resetTime":"2026-11-27T00:00:00Z"},
                {"window":"SESSION","remainingFraction":1.0,"disabled":true},
                {"window":"SESSION"}
            ]}]}}), &Value::Null, 0).unwrap();
        assert_eq!(ag.windows.len(), 1);
        assert_eq!(ag.windows[0].minutes, Some(10_080));
        assert_eq!(ag.windows[0].remaining, 51.0);
        let dsh = deepseek_quota(&json!({"balance_infos":[{"currency":"CNY","total_balance":"0.00"}]}), 0).unwrap();
        assert_eq!(dsh.balances[0].amount, 0.0);
    }
}

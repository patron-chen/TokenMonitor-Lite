use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::{atomic::{AtomicBool, Ordering}, mpsc, Arc, Mutex},
    thread::{self, JoinHandle},
    time::Instant,
};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tauri::{State, WebviewWindow};

use crate::{
    engine::{current_span, Engine},
    model::{Activity, Period, SessionPage, Summary, PAGE_SIZE},
    quota::QuotaCache,
    settings::PreferencesStore,
};

mod config;
pub(crate) mod data;
mod runtime;
mod transport;

use config::{Binding, Config, Profile};
use data::{SharedQuota, Stats, UsageSnapshot, SESSION_LIMIT};
use runtime::{HubStatus, Signal};

pub(crate) struct Sync
{
    root: PathBuf,
    state: Mutex<Shared>,
    sender: mpsc::Sender<Signal>,
    stopped: AtomicBool,
    worker: Mutex<Option<JoinHandle<()>>>,
    engine: Arc<Engine>,
    quota: Arc<QuotaCache>,
    preferences: Arc<PreferencesStore>,
    changed: Box<dyn Fn() + Send + std::marker::Sync>,
}

struct Shared
{
    config: Config,
    generation: u64,
    stats: Option<Stats>,
    local: Option<UsageSnapshot>,
    phase: &'static str,
    error: Option<String>,
    last_upload: Option<i64>,
    titles_allowed: bool,
    clock: Option<(i64, Instant)>,
}

impl Shared
{
    fn now(&self) -> DateTime<Utc>
    {
        self.clock.and_then(|(time, instant)| DateTime::from_timestamp_millis(time.saturating_add(instant.elapsed().as_millis() as i64)))
            .unwrap_or_else(Utc::now)
    }

    fn reset(&mut self, same_hub: bool)
    {
        self.generation += 1;
        if same_hub
        {
            if let Some(stats) = &mut self.stats { stats.clear_titles(); }
            if let Some(usage) = &mut self.local { usage.clear_titles(); }
        }
        else
        {
            self.stats = None;
            self.local = None;
            self.last_upload = None;
            self.clock = None;
        }
        self.phase = if self.config.active().is_some() { "connecting" } else { "local" };
        self.error = None;
        self.titles_allowed = false;
    }

    fn snapshots(&self, scope: &str) -> Vec<&UsageSnapshot>
    {
        let own = self.config.device_id.as_str();
        let mut snapshots = self.stats.iter().flat_map(|state| &state.devices)
            .filter(|device| (scope == "all" || scope == device.snapshot.device_id)
                && (self.local.is_none() || device.snapshot.device_id != own))
            .filter_map(|device| device.snapshot.usage.as_ref()).collect::<Vec<_>>();
        if scope == "all" || scope == own { snapshots.extend(self.local.iter()); }
        snapshots
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CachedStats
{
    profile_id: String,
    url: String,
    stats: Stats,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SyncState
{
    active: Option<String>,
    profiles: Vec<ProfileInfo>,
    device_id: String,
    device_name: String,
    interval_ms: u64,
    phase: &'static str,
    error: Option<String>,
    last_upload: Option<i64>,
    titles_allowed: bool,
    share_titles: bool,
    cleanup_pending: bool,
    devices: Vec<DeviceInfo>,
}

#[derive(Serialize)]
struct ProfileInfo
{
    id: String,
    name: String,
    url: String,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct DeviceInfo
{
    id: String,
    name: String,
    last_upload: Option<i64>,
    online: bool,
    local: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SyncView
{
    summary: Option<Summary>,
    activity: Option<Activity>,
    devices: Vec<DeviceUsage>,
    remote_quotas: Vec<RemoteQuota>,
    local_tools: Vec<String>,
}

#[derive(Serialize)]
struct DeviceUsage
{
    #[serde(flatten)]
    device: DeviceInfo,
    summary: Option<Summary>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct RemoteQuota
{
    device_id: String,
    device_name: String,
    #[serde(flatten)]
    reading: SharedQuota,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ProfileDraft
{
    id: Option<String>,
    name: String,
    url: String,
    secret: String,
}

impl Sync
{
    pub(crate) fn start(
        root: &Path, engine: Arc<Engine>, quota: Arc<QuotaCache>, preferences: Arc<PreferencesStore>,
        changed: impl Fn() + Send + std::marker::Sync + 'static,
    ) -> Result<Arc<Self>, String>
    {
        let (config, error) = match Config::load(root)
        {
            Ok(config) => (config, None),
            Err(error) => (Config::fresh()?, Some(error)),
        };
        let cached: Option<CachedStats> = fs::read(root.join("sync-cache.json")).ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok());
        let stats = config.active().and_then(|profile| cached.filter(|cache| {
            cache.profile_id == profile.id && cache.url == profile.binding.url && cache.stats.hub_id == profile.binding.hub_id
        })).map(|mut cache| { cache.stats.clear_titles(); cache.stats });
        let last_upload = stats.as_ref().and_then(|stats| stats.devices.iter()
            .find(|device| device.snapshot.device_id == config.device_id).map(|device| device.last_upload));
        let phase = if config.active().is_some() { "connecting" } else { "local" };
        engine.set_sync_live(config.active().is_some() && config.interval_ms == 0);
        let state = Shared {
            config, generation: 0, stats, local: None, phase, error, last_upload,
            titles_allowed: false, clock: None,
        };
        let (sender, receiver) = mpsc::channel();
        let sync = Arc::new(Self {
            root: root.into(), state: Mutex::new(state), sender, stopped: AtomicBool::new(false),
            worker: Mutex::new(None), engine, quota, preferences, changed: Box::new(changed),
        });
        let owner = sync.clone();
        let worker = thread::Builder::new().name("lite-hub".into()).spawn(move || runtime::run(owner, receiver))
            .map_err(|_| "workerUnavailable")?;
        *sync.worker.lock().expect("sync worker") = Some(worker);
        Ok(sync)
    }

    pub(crate) fn usage_changed(&self) { let _ = self.sender.send(Signal::Usage); }
    pub(crate) fn quota_changed(&self) { let _ = self.sender.send(Signal::Quota); }
    pub(crate) fn sync_now(&self) { let _ = self.sender.send(Signal::Manual); }

    pub(crate) fn shutdown(&self)
    {
        self.stopped.store(true, Ordering::Relaxed);
        let _ = self.sender.send(Signal::Wake);
        if let Some(worker) = self.worker.lock().expect("sync worker").take() { let _ = worker.join(); }
    }

    fn notify(&self) { (self.changed)(); }

    fn device_rows(state: &Shared) -> Vec<DeviceInfo>
    {
        let now = state.now().timestamp_millis();
        let mut devices = state.stats.iter().flat_map(|stats| &stats.devices).map(|device| {
            let local = device.snapshot.device_id == state.config.device_id;
            DeviceInfo {
                id: device.snapshot.device_id.clone(),
                name: if local { state.config.device_name.clone() } else { device.snapshot.name.clone() },
                last_upload: Some(device.last_upload),
                online: if local { state.phase == "connected" } else { device.online(now) },
                local,
            }
        }).collect::<Vec<_>>();
        if state.config.active().is_some() && !devices.iter().any(|device| device.local)
        {
            devices.push(DeviceInfo {
                id: state.config.device_id.clone(), name: state.config.device_name.clone(),
                last_upload: state.last_upload, online: state.phase == "connected", local: true,
            });
        }
        devices.sort_by(|a, b| b.local.cmp(&a.local).then(b.online.cmp(&a.online))
            .then(b.last_upload.cmp(&a.last_upload)).then(a.id.cmp(&b.id)));
        devices
    }

    pub(crate) fn status(&self) -> SyncState
    {
        let state = self.state.lock().expect("sync state");
        let config = &state.config;
        SyncState {
            active: config.active.clone(), device_id: config.device_id.clone(), device_name: config.device_name.clone(),
            interval_ms: config.interval_ms, phase: state.phase, error: state.error.clone(), last_upload: state.last_upload,
            titles_allowed: state.titles_allowed, share_titles: config.active().is_some_and(|profile| profile.share_titles),
            cleanup_pending: !config.revocations.is_empty(),
            profiles: config.profiles.iter().map(|item| ProfileInfo {
                id: item.id.clone(), name: item.name.clone(), url: item.binding.url.clone(),
            }).collect(),
            devices: Self::device_rows(&state),
        }
    }

    pub(crate) fn summary(&self, period: Period) -> Option<Summary>
    {
        let state = self.state.lock().expect("sync state");
        data::summary(state.snapshots("all").into_iter(), period, state.now())
    }

    fn view(&self, period: Period, scope: &str) -> SyncView
    {
        let local_quota = self.quota.cached(self.preferences.get().quotas.tools).unwrap_or_default().shared_readings();
        let state = self.state.lock().expect("sync state");
        let now = state.now();
        let snapshots = state.snapshots(scope);
        let devices = if state.config.active().is_none() { Vec::new() } else {
            Self::device_rows(&state).into_iter().map(|device| {
                let summary = data::summary(state.snapshots(&device.id).into_iter(), period, now);
                DeviceUsage { device, summary }
            }).collect()
        };
        let (local_tools, remote_quotas) = Self::quota_view(&state, scope, local_quota);
        SyncView {
            summary: data::summary(snapshots.iter().copied(), period, now),
            activity: data::activity(&snapshots, now), devices, remote_quotas, local_tools,
        }
    }

    fn quota_view(state: &Shared, scope: &str, local: Vec<SharedQuota>) -> (Vec<String>, Vec<RemoteQuota>)
    {
        let own = &state.config.device_id;
        let mut readings = BTreeMap::<(String, String), RemoteQuota>::new();
        for device in state.stats.iter().flat_map(|stats| &stats.devices)
        {
            let snapshot = &device.snapshot;
            if snapshot.device_id == *own || (scope != "all" && scope != snapshot.device_id) { continue; }
            for reading in &snapshot.quotas
            {
                let id = reading.account.clone().unwrap_or_else(|| snapshot.device_id.clone());
                let key = (reading.tool.clone(), id);
                if readings.get(&key).is_none_or(|previous| previous.reading.observed_at < reading.observed_at)
                {
                    readings.insert(key, RemoteQuota {
                        device_id: snapshot.device_id.clone(), device_name: snapshot.name.clone(), reading: reading.clone(),
                    });
                }
            }
        }
        let mut local_tools = Vec::new();
        if scope == "all" || scope == "local" || scope == own
        {
            for reading in local
            {
                if let Some(account) = reading.account
                {
                    let key = (reading.tool.clone(), account);
                    if let Some(remote) = readings.get(&key)
                    {
                        if remote.reading.observed_at > reading.observed_at { continue; }
                        readings.remove(&key);
                    }
                }
                local_tools.push(reading.tool);
            }
        }
        (local_tools, readings.into_values().collect())
    }

    fn sessions(&self, period: Period, scope: &str, filter: Option<&str>, query: &str, page: u32, preview: bool) -> Result<SessionPage, String>
    {
        let (mut rows, local, mut omitted) = {
            let state = self.state.lock().expect("sync state");
            let own = &state.config.device_id;
            let now = state.now();
            let mut rows = Vec::new();
            let mut omitted = 0;
            for device in state.stats.iter().flat_map(|stats| &stats.devices)
            {
                if &device.snapshot.device_id == own || (scope != "all" && scope != device.snapshot.device_id) { continue; }
                if let Some(list) = device.snapshot.usage.as_ref().and_then(|usage| usage.summaries(period, now))
                {
                    rows.extend(list.rows.iter().map(|row| row.display(device)));
                    omitted += list.omitted;
                }
            }
            (rows, scope == "all" || scope == own || scope == "local", omitted)
        };
        if local
        {
            if rows.is_empty() && omitted == 0
            {
                return self.engine.sessions(period, filter, query, page, preview).map_err(|_| "sessionsUnavailable".into());
            }
            let span = current_span(period);
            let result = self.engine.cache.sessions(period, &self.engine.scope_key(&span), None, "", 0, SESSION_LIMIT)
                .map_err(|_| "sessionsUnavailable")?;
            omitted += result.total.saturating_sub(result.rows.len() as u64);
            rows.extend(result.rows);
        }
        let tools = rows.iter().map(|row| row.tool.clone()).collect::<BTreeSet<_>>().into_iter().collect::<Vec<_>>();
        let query = query.trim().to_lowercase();
        rows.retain(|row| {
            filter.is_none_or(|value| value == row.tool) && (query.is_empty() || [&row.title, &row.tool, &row.id].into_iter()
                .chain(row.models.iter()).chain(row.device_name.iter()).any(|value| value.to_lowercase().contains(&query)))
        });
        rows.sort_by(|a, b| b.last_used_at.cmp(&a.last_used_at).then(a.tool.cmp(&b.tool)).then(a.id.cmp(&b.id)));
        let total = rows.len() as u64;
        let limit = if preview { u32::from(self.preferences.get().home_session_preview_limit()) } else { PAGE_SIZE };
        let mut rows = rows.into_iter().skip(page as usize * PAGE_SIZE as usize).take(limit as usize).collect::<Vec<_>>();
        for row in rows.iter_mut().filter(|row| row.device_id.is_none())
        {
            crate::detail::enrich_sessions(&self.engine.sources, std::slice::from_mut(row));
        }
        Ok(SessionPage { rows, total, tools, omitted: (omitted > 0).then_some(omitted) })
    }

    fn probe(&self, draft: &ProfileDraft) -> Result<(String, String, Option<String>, HubStatus, u64), String>
    {
        let url = config::url(&draft.url)?;
        let (saved, generation) = {
            let state = self.state.lock().expect("sync state");
            let current = draft.id.as_ref().and_then(|id| state.config.profiles.iter().find(|profile| &profile.id == id));
            (current.filter(|profile| profile.binding.url == url).map(|profile| profile.binding.secret.clone()), state.generation)
        };
        let input = draft.secret.trim();
        let secret = if input.is_empty()
        {
            config::unprotect(saved.as_deref().ok_or("invalidSecret")?)?
        }
        else
        {
            config::validate_secret(input)?;
            input.to_string()
        };
        let checked = runtime::probe(&url, &secret)?;
        Ok((url, secret, saved, checked, generation))
    }

    fn save_profile(&self, draft: ProfileDraft) -> Result<SyncState, String>
    {
        let name = data::label(&draft.name, 120);
        if name.is_empty() { return Err("invalidName".into()); }
        let (url, secret, saved, checked, generation) = self.probe(&draft)?;
        let encrypted = if draft.secret.trim().is_empty() { saved.ok_or("invalidSecret")? }
            else { config::protect(&secret)? };
        let binding = Binding { url, hub_id: checked.hub_id, secret: encrypted };
        {
            let mut state = self.state.lock().expect("sync state");
            if generation != state.generation { return Err("connectionChanged".into()); }
            let mut next = state.config.clone();
            let id = match draft.id
            {
                Some(id) if next.profiles.iter().any(|profile| profile.id == id) => id,
                Some(_) => return Err("connectionChanged".into()),
                None => config::random_id()?,
            };
            let same = next.active().is_some_and(|old| {
                old.id == id && old.binding.hub_id == binding.hub_id && old.binding.url == binding.url
                    && config::unprotect(&old.binding.secret).as_deref() == Ok(secret.as_str())
            });
            if !same { next.stop_sharing(); }
            // A rotated key can clear titles on the same verified Hub.
            for previous in &mut next.revocations
            {
                if previous.url == binding.url && previous.hub_id == binding.hub_id
                {
                    previous.secret.clone_from(&binding.secret);
                }
            }
            let share = same && next.active().is_some_and(|old| old.share_titles);
            let profile = Profile { id: id.clone(), name, binding, share_titles: share };
            if let Some(previous) = next.profiles.iter_mut().find(|old| old.id == id) { *previous = profile; }
            else { next.profiles.push(profile); }
            next.active = Some(id);
            next.save(&self.root)?;
            state.config = next;
            state.reset(same);
            self.engine.set_sync_live(state.config.interval_ms == 0);
        }
        self.notify();
        self.sync_now();
        Ok(self.status())
    }

    fn configure(&self, change: impl FnOnce(&mut Config, bool) -> Result<bool, String>) -> Result<SyncState, String>
    {
        {
            let mut state = self.state.lock().expect("sync state");
            let mut next = state.config.clone();
            let reset = change(&mut next, state.titles_allowed)?;
            let same_hub = next.active == state.config.active;
            next.save(&self.root)?;
            state.config = next;
            if reset { state.reset(same_hub); }
            self.engine.set_sync_live(state.config.active().is_some() && state.config.interval_ms == 0);
        }
        let _ = self.sender.send(Signal::Manual);
        self.notify();
        Ok(self.status())
    }
}

fn check_window(window: &WebviewWindow) -> Result<(), String>
{
    if window.label() == crate::WINDOW { Ok(()) } else { Err("invalidWindow".into()) }
}

#[tauri::command]
pub(crate) fn get_sync_state(window: WebviewWindow, sync: State<'_, Arc<Sync>>) -> Result<SyncState, String>
{
    check_window(&window)?;
    Ok(sync.status())
}

#[tauri::command]
pub(crate) async fn test_sync_profile(window: WebviewWindow, sync: State<'_, Arc<Sync>>, draft: ProfileDraft) -> Result<HubStatus, String>
{
    check_window(&window)?;
    let sync = sync.inner().clone();
    tauri::async_runtime::spawn_blocking(move || sync.probe(&draft).map(|(_, _, _, checked, _)| checked))
        .await.map_err(|_| "workerUnavailable")?
}

#[tauri::command]
pub(crate) async fn save_sync_profile(window: WebviewWindow, sync: State<'_, Arc<Sync>>, draft: ProfileDraft) -> Result<SyncState, String>
{
    check_window(&window)?;
    let sync = sync.inner().clone();
    tauri::async_runtime::spawn_blocking(move || sync.save_profile(draft)).await.map_err(|_| "workerUnavailable")?
}

#[tauri::command]
pub(crate) fn activate_sync_profile(window: WebviewWindow, sync: State<'_, Arc<Sync>>, id: Option<String>) -> Result<SyncState, String>
{
    check_window(&window)?;
    sync.configure(|config, _| {
        if id.as_ref().is_some_and(|id| !config.profiles.iter().any(|profile| &profile.id == id))
        {
            return Err("connectionChanged".into());
        }
        if id == config.active { return Ok(false); }
        config.stop_sharing();
        config.active = id;
        Ok(true)
    })
}

#[tauri::command]
pub(crate) fn remove_sync_profile(window: WebviewWindow, sync: State<'_, Arc<Sync>>, id: String) -> Result<SyncState, String>
{
    check_window(&window)?;
    sync.configure(|config, _| {
        let active = config.active.as_ref() == Some(&id);
        if active { config.stop_sharing(); }
        config.profiles.retain(|profile| profile.id != id);
        if active { config.active = config.profiles.first().map(|profile| profile.id.clone()); }
        Ok(active)
    })
}

#[tauri::command]
pub(crate) fn set_sync_device(window: WebviewWindow, sync: State<'_, Arc<Sync>>, name: String, interval_ms: u64) -> Result<SyncState, String>
{
    check_window(&window)?;
    let name = data::label(&name, 120);
    if name.is_empty() { return Err("invalidName".into()); }
    if !config::INTERVALS.contains(&interval_ms) { return Err("invalidInterval".into()); }
    sync.configure(|config, _| {
        config.device_name = name;
        config.interval_ms = interval_ms;
        Ok(false)
    })
}

#[tauri::command]
pub(crate) fn set_sync_titles(window: WebviewWindow, sync: State<'_, Arc<Sync>>, enabled: bool) -> Result<SyncState, String>
{
    check_window(&window)?;
    sync.configure(|config, allowed| {
        let profile = config.active().ok_or("connectionChanged")?;
        if enabled && !allowed { return Err("titlesUnavailable".into()); }
        if enabled == profile.share_titles { return Ok(false); }
        if enabled
        {
            let Some(profile) = config.profiles.iter_mut().find(|item| Some(&item.id) == config.active.as_ref()) else {
                return Err("connectionChanged".into());
            };
            profile.share_titles = true;
        }
        else { config.stop_sharing(); }
        Ok(true)
    })
}

#[tauri::command]
pub(crate) fn sync_immediately(window: WebviewWindow, sync: State<'_, Arc<Sync>>) -> Result<(), String>
{
    check_window(&window)?;
    sync.sync_now();
    Ok(())
}

#[tauri::command]
pub(crate) fn get_sync_view(window: WebviewWindow, sync: State<'_, Arc<Sync>>, period: Period, scope: String) -> Result<SyncView, String>
{
    check_window(&window)?;
    Ok(sync.view(period, &scope))
}

#[tauri::command]
pub(crate) async fn list_sync_sessions(
    window: WebviewWindow, sync: State<'_, Arc<Sync>>, period: Period, scope: String,
    tool: Option<String>, query: String, page: u32, preview: bool,
) -> Result<SessionPage, String>
{
    check_window(&window)?;
    let sync = sync.inner().clone();
    tauri::async_runtime::spawn_blocking(move || sync.sessions(period, &scope, tool.as_deref(), &query, page, preview))
        .await.map_err(|_| "workerUnavailable")?
}

#[tauri::command]
pub(crate) async fn remove_sync_device(
    window: WebviewWindow, sync: State<'_, Arc<Sync>>, profile_id: String, id: String,
) -> Result<(), String>
{
    check_window(&window)?;
    if id.len() != 32 || !id.bytes().all(|ch| ch.is_ascii_hexdigit()) { return Err("invalidDevice".into()); }
    let binding = {
        let state = sync.state.lock().expect("sync state");
        if state.config.device_id == id { return Err("invalidDevice".into()); }
        state.config.active().filter(|profile| profile.id == profile_id)
            .map(|profile| profile.binding.clone()).ok_or("connectionChanged")?
    };
    tauri::async_runtime::spawn_blocking(move || {
        let secret = runtime::check_binding(&binding)?;
        let _: serde_json::Value = transport::request(&binding.url, "DELETE", &format!("/devices/{id}"), &secret, None)?;
        Ok(())
    }).await.map_err(|_| "workerUnavailable")?
}

#[cfg(test)]
mod tests
{
    use super::*;
    use data::{Device, Snapshot};

    fn reading(account: Option<&str>, observed_at: i64) -> SharedQuota
    {
        SharedQuota {
            account: account.map(str::to_owned), observed_at, tool: "codex".into(),
            plan: None, windows: Vec::new(), balances: Vec::new(), banked_reset: None,
        }
    }

    fn device(id: &str, account: Option<&str>, observed_at: i64) -> Device
    {
        Device {
            last_seen: observed_at, last_upload: observed_at,
            snapshot: Snapshot {
                device_id: id.into(), name: id.into(), interval_ms: 0, sequence: 1,
                usage: None, quotas: vec![reading(account, observed_at)], title_grant: None,
            },
        }
    }

    #[test]
    fn known_quota_accounts_pick_latest_and_unknown_accounts_stay_per_device()
    {
        let mut config = Config::fresh().unwrap();
        config.device_id = "own".into();
        let state = Shared {
            config, generation: 0, local: None, phase: "connected", error: None, last_upload: None,
            titles_allowed: false, clock: None,
            stats: Some(Stats { hub_id: "test".into(), revision: 1, now: 10, devices: vec![
                device("old", Some("known"), 10), device("new", Some("known"), 20),
                device("one", None, 20), device("two", None, 30), device("own", Some("known"), 99),
            ] }),
        };
        let (local_tools, remote) = Sync::quota_view(&state, "all", vec![reading(Some("known"), 15)]);
        assert!(local_tools.is_empty());
        assert_eq!(remote.iter().map(|row| row.device_id.as_str()).collect::<Vec<_>>(), ["new", "one", "two"]);
        let (local_tools, remote) = Sync::quota_view(&state, "all", vec![reading(Some("known"), 25)]);
        assert_eq!(local_tools, ["codex"]);
        assert_eq!(remote.iter().map(|row| row.device_id.as_str()).collect::<Vec<_>>(), ["one", "two"]);
    }
}

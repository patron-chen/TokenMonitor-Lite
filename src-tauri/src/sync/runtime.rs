use std::{
    sync::{atomic::{AtomicBool, Ordering}, mpsc, Arc},
    thread,
    time::{Duration, Instant},
};

use chrono::{NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{model::system_zone, proxy};

use super::{
    config::{self, Binding, Profile},
    data::{Snapshot, Stats, UsageSnapshot},
    transport::{self, Stream},
    CachedStats, Sync,
};

pub(super) enum Signal
{
    Usage,
    Quota,
    Manual,
    Wake,
    RevocationFinished(Binding, bool),
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct HubStatus
{
    version: u32,
    pub hub_id: String,
    titles_allowed: bool,
}

pub(super) fn probe(url: &str, secret: &str) -> Result<HubStatus, String>
{
    config::url(url)?;
    config::validate_secret(secret)?;
    let status: HubStatus = transport::request(url, "GET", "/status", secret, None)?;
    if status.version != 1 || status.hub_id.len() != 36 { return Err("incompatible".into()); }
    Ok(status)
}

pub(super) fn check_binding(binding: &Binding) -> Result<String, String>
{
    let secret = config::unprotect(&binding.secret)?;
    if probe(&binding.url, &secret)?.hub_id != binding.hub_id
    {
        return Err("hubChanged".into());
    }
    Ok(secret)
}

#[derive(Deserialize)]
struct Consent
{
    grant: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Ack
{
    last_upload: i64,
    revision: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Presence
{
    device_id: String,
    last_seen: i64,
}

#[derive(Deserialize)]
struct Heartbeat
{
    now: i64,
    revision: u64,
    presence: Vec<Presence>,
}

type Job = mpsc::Receiver<Result<UsageSnapshot, String>>;

struct Connection
{
    generation: u64,
    profile: Profile,
    secret: Option<String>,
    stream: Option<Stream>,
    proxy: Option<proxy::ProxySettings>,
    stream_live: bool,
    stream_retry: Instant,
    network_retry: Instant,
    network_backoff: u64,
    heartbeat: Instant,
    fetch: bool,
    wanted_revision: u64,
    read_revision: Option<u64>,
    sequence: u64,
    grant: Option<String>,
    allow_titles: bool,
    scan: Option<Job>,
    cancel: Arc<AtomicBool>,
    scan_due: Instant,
    latest_day: Option<NaiveDate>,
    need_scan: bool,
    use_graph: bool,
    upload: bool,
    immediate: bool,
    last_upload: Option<Instant>,
    last_payload: Option<Vec<u8>>,
}

impl Connection
{
    fn new(generation: u64, profile: Profile) -> Self
    {
        let now = Instant::now();
        Self {
            generation, profile, secret: None, stream: None, proxy: proxy::current(), stream_live: false,
            stream_retry: now, network_retry: now, network_backoff: 2, heartbeat: now, fetch: true,
            wanted_revision: 0, read_revision: None, sequence: 0, grant: None, allow_titles: false,
            scan: None, cancel: Arc::new(AtomicBool::new(false)), scan_due: now, latest_day: None,
            need_scan: true, use_graph: true, upload: true, immediate: true, last_upload: None, last_payload: None,
        }
    }

    fn signal(&mut self, signal: &Signal)
    {
        match signal
        {
            Signal::Usage => self.need_scan = true,
            Signal::Quota => self.upload = true,
            Signal::Manual =>
            {
                self.need_scan = true;
                self.upload = true;
                self.immediate = true;
                self.use_graph = true;
                self.fetch = true;
                self.network_retry = Instant::now();
                self.scan_due = Instant::now();
            }
            Signal::Wake | Signal::RevocationFinished(_, _) => {}
        }
    }

    fn update(&self, runtime: &Sync, action: impl FnOnce(&mut super::Shared))
    {
        let mut state = runtime.state.lock().expect("sync state");
        if state.generation == self.generation { action(&mut state); }
    }

    fn current(&self, runtime: &Sync) -> bool
    {
        !runtime.stopped.load(Ordering::Relaxed)
            && runtime.state.lock().expect("sync state").generation == self.generation
    }

    fn phase(&self, runtime: &Sync, phase: &'static str, error: Option<&str>)
    {
        let mut changed = false;
        self.update(runtime, |state| {
            if state.phase != phase || state.error.as_deref() != error
            {
                state.phase = phase;
                state.error = error.map(str::to_owned);
                if phase == "offline"
                {
                    if let Some(stats) = &mut state.stats { stats.clear_titles(); }
                }
                changed = true;
            }
        });
        if changed { runtime.notify(); }
    }

    fn network_failed(&mut self, runtime: &Sync, error: &str)
    {
        self.phase(runtime, "offline", Some(error));
        self.stream = None;
        self.stream_live = false;
        self.secret = None;
        self.network_retry = Instant::now() + Duration::from_secs(self.network_backoff);
        self.network_backoff = (self.network_backoff * 2).min(60);
        self.fetch = true;
    }

    fn collect(&mut self, runtime: &Sync, now: Instant, interval: Duration)
    {
        let today = Utc::now().with_timezone(&system_zone()).date_naive();
        if self.latest_day.is_some_and(|day| day != today)
        {
            self.need_scan = true;
            self.use_graph = true;
        }
        if let Some(scan) = &self.scan
        {
            match scan.try_recv()
            {
                Ok(Ok(mut snapshot)) =>
                {
                    self.latest_day = Some(snapshot.day);
                    self.update(runtime, |state| {
                        if snapshot.activity.is_none()
                        {
                            snapshot.activity = state.local.as_ref().filter(|old| old.zone == snapshot.zone)
                                .and_then(|old| old.activity.clone());
                        }
                        state.local = Some(snapshot);
                    });
                    self.scan = None;
                    self.upload = true;
                    runtime.notify();
                }
                Ok(Err(_)) | Err(mpsc::TryRecvError::Disconnected) =>
                {
                    self.scan = None;
                    self.scan_due = now + Duration::from_secs(15);
                    self.need_scan = true;
                    self.use_graph = true;
                    self.phase(runtime, if self.stream_live { "connected" } else { "offline" }, Some("collectionFailed"));
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        let scheduled = self.last_upload.is_none_or(|sent| now.saturating_duration_since(sent) >= interval);
        if self.scan.is_none() && self.need_scan && now >= self.scan_due && (self.immediate || scheduled)
        {
            self.need_scan = false;
            self.scan = Some(runtime.engine.sync_snapshot(self.grant.is_some(), self.use_graph, self.cancel.clone()));
            self.use_graph = false;
        }
    }

    fn step(&mut self, runtime: &Sync) -> Result<(), String>
    {
        let now = Instant::now();
        let (device_id, device_name, interval_ms, pending_revoke) = {
            let state = runtime.state.lock().expect("sync state");
            let config = &state.config;
            let pending = config.revocations.iter().any(|old| old.url == self.profile.binding.url && old.hub_id == self.profile.binding.hub_id);
            (config.device_id.clone(), config.device_name.clone(), config.interval_ms, pending)
        };
        let interval = Duration::from_millis(interval_ms);
        self.collect(runtime, now, interval);
        if !self.current(runtime) || now < self.network_retry { return Ok(()); }

        let binding = self.profile.binding.clone();
        if self.secret.is_none()
        {
            let secret = config::unprotect(&binding.secret)?;
            let status = probe(&binding.url, &secret)?;
            if status.hub_id != binding.hub_id { return Err("hubChanged".into()); }
            self.allow_titles = status.titles_allowed;
            if !self.allow_titles { self.grant = None; }
            self.update(runtime, |state| state.titles_allowed = status.titles_allowed);
            self.secret = Some(secret);
            self.fetch = true;
        }
        if !self.current(runtime) { return Ok(()); }
        let proxy = proxy::current();
        if proxy != self.proxy
        {
            self.proxy = proxy;
            self.stream = None;
            self.stream_live = false;
            self.stream_retry = now;
            self.fetch = true;
        }
        let secret = self.secret.clone().expect("verified secret");
        if self.stream.is_none() && now >= self.stream_retry
        {
            self.stream = Some(Stream::start(binding.url.clone(), secret.clone()));
            self.phase(runtime, "connecting", None);
            self.fetch = true;
        }
        if let Some(stream) = &self.stream
        {
            loop
            {
                match stream.events.try_recv()
                {
                    Ok(revision) =>
                    {
                        self.wanted_revision = revision;
                        self.stream_live = true;
                        self.phase(runtime, "connected", None);
                        self.network_backoff = 2;
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) =>
                    {
                        self.stream = None;
                        self.stream_live = false;
                        self.stream_retry = now + Duration::from_secs(5);
                        self.secret = None;
                        self.phase(runtime, "offline", Some("streamDisconnected"));
                        return Ok(());
                    }
                }
            }
        }

        if !self.current(runtime) { return Ok(()); }
        if self.profile.share_titles && self.allow_titles && !pending_revoke && self.grant.is_none()
        {
            let path = format!("/devices/{device_id}/title-consent");
            let consent: Consent = transport::request(&binding.url, "PUT", &path, &secret, Some(r#"{"enabled":true}"#))?;
            self.grant = consent.grant;
            self.need_scan = true;
            self.immediate = true;
        }

        if !self.current(runtime) { return Ok(()); }
        if self.fetch || self.read_revision.is_none_or(|revision| revision < self.wanted_revision)
        {
            let stats: Stats = transport::request(&binding.url, "GET", "/stats", &secret, None)?;
            if stats.hub_id != binding.hub_id { return Err("hubChanged".into()); }
            self.record_stats(runtime, stats, &device_id);
            self.fetch = false;
        }

        if !self.current(runtime) { return Ok(()); }
        if now >= self.heartbeat
        {
            let body = json!({ "deviceId": device_id }).to_string();
            let beat: Heartbeat = transport::request(&binding.url, "POST", "/heartbeat", &secret, Some(&body))?;
            self.wanted_revision = self.wanted_revision.max(beat.revision);
            self.heartbeat = now + Duration::from_secs(60);
            self.update(runtime, |state| {
                state.clock = Some((beat.now, Instant::now()));
                if let Some(stats) = &mut state.stats
                {
                    for device in &mut stats.devices
                    {
                        if let Some(presence) = beat.presence.iter().find(|item| item.device_id == device.snapshot.device_id)
                        {
                            device.last_seen = presence.last_seen;
                        }
                    }
                }
            });
            runtime.notify();
        }

        if self.current(runtime) && self.upload
            && (self.immediate || self.last_upload.is_none_or(|sent| now.saturating_duration_since(sent) >= interval))
        {
            let usage = {
                let state = runtime.state.lock().expect("sync state");
                state.local.clone().or_else(|| state.stats.as_ref()?.devices.iter()
                    .find(|device| device.snapshot.device_id == device_id)?.snapshot.usage.clone())
            };
            // A first failed collection must not replace the Hub's last valid usage with zero.
            if usage.is_some()
            {
                let quotas = runtime.quota.cached(runtime.preferences.get().quotas.tools).unwrap_or_default().shared_readings();
                let mut snapshot = Snapshot {
                    device_id, name: device_name, interval_ms, sequence: 0, usage, quotas, title_grant: self.grant.clone(),
                };
                if snapshot.title_grant.is_none()
                {
                    if let Some(usage) = &mut snapshot.usage { usage.clear_titles(); }
                }
                let observed = snapshot.usage.as_ref().map(|report| report.observed_at).unwrap_or_default();
                if let Some(usage) = &mut snapshot.usage { usage.observed_at = 0; }
                let fingerprint = snapshot.encode()?;
                if self.last_payload.as_ref() != Some(&fingerprint)
                {
                    if let Some(usage) = &mut snapshot.usage { usage.observed_at = observed; }
                    self.sequence += 1;
                    snapshot.sequence = self.sequence;
                    let bytes = snapshot.encode()?;
                    let body = std::str::from_utf8(&bytes).expect("serialized snapshot");
                    let ack: Ack = transport::request(&binding.url, "POST", "/ingest", &secret, Some(body))?;
                    self.update(runtime, |state| state.last_upload = Some(ack.last_upload));
                    self.wanted_revision = self.wanted_revision.max(ack.revision);
                    self.last_payload = Some(fingerprint);
                    self.last_upload = Some(Instant::now());
                    runtime.notify();
                }
                self.upload = false;
                self.immediate = false;
            }
        }
        Ok(())
    }

    fn record_stats(&mut self, runtime: &Sync, mut stats: Stats, own: &str)
    {
        self.read_revision = Some(stats.revision);
        let own_device = stats.devices.iter().find(|device| device.snapshot.device_id == own);
        self.sequence = self.sequence.max(own_device.map_or(0, |device| device.snapshot.sequence));
        let last_upload = own_device.map(|device| device.last_upload);
        let mut cached = stats.clone();
        cached.clear_titles();
        let cache = CachedStats { profile_id: self.profile.id.clone(), url: self.profile.binding.url.clone(), stats: cached };
        let bytes = serde_json::to_vec(&cache).ok();
        self.update(runtime, |state| {
            if state.phase == "offline" { stats.clear_titles(); }
            state.last_upload = state.last_upload.max(last_upload);
            state.clock = Some((stats.now, Instant::now()));
            state.stats = Some(stats);
            if let Some(bytes) = bytes
            {
                let _ = config::write(&runtime.root, "sync-cache.json", &bytes);
            }
        });
        runtime.notify();
    }
}

impl Drop for Connection
{
    fn drop(&mut self) { self.cancel.store(true, Ordering::Relaxed); }
}

pub(super) fn run(runtime: Arc<Sync>, receiver: mpsc::Receiver<Signal>)
{
    let mut connection: Option<Connection> = None;
    let mut cleanup_at = Instant::now();
    let mut cleanup_index = 0usize;
    let mut cleanup_running = false;
    while !runtime.stopped.load(Ordering::Relaxed)
    {
        let (generation, profile, device_id, revoke) = {
            let state = runtime.state.lock().expect("sync state");
            let config = &state.config;
            let revoke = if config.revocations.is_empty() { None }
                else { Some(config.revocations[cleanup_index % config.revocations.len()].clone()) };
            (state.generation, config.active().cloned(), config.device_id.clone(), revoke)
        };
        if connection.as_ref().is_none_or(|conn| conn.generation != generation)
        {
            connection = profile.map(|profile| Connection::new(generation, profile));
        }
        if let Some(binding) = revoke.filter(|_| !cleanup_running && Instant::now() >= cleanup_at)
        {
            cleanup_running = true;
            cleanup_index = cleanup_index.wrapping_add(1);
            cleanup_at = Instant::now() + Duration::from_secs(30);
            let sender = runtime.sender.clone();
            thread::spawn(move || {
                // Retain the original destination and encrypted authorization until it acknowledges removal.
                let result = check_binding(&binding).and_then(|secret| {
                    transport::request::<Consent>(&binding.url, "PUT", &format!("/devices/{device_id}/title-consent"),
                        &secret, Some(r#"{"enabled":false}"#))
                });
                let _ = sender.send(Signal::RevocationFinished(binding, result.is_ok()));
            });
        }
        if let Some(conn) = &mut connection
        {
            if let Err(error) = conn.step(&runtime) { conn.network_failed(&runtime, &error); }
        }
        if let Ok(first) = receiver.recv_timeout(Duration::from_millis(250))
        {
            for signal in std::iter::once(first).chain(receiver.try_iter())
            {
                match &signal
                {
                    Signal::RevocationFinished(binding, acknowledged) =>
                    {
                        cleanup_running = false;
                        if !acknowledged { continue; }
                        let mut state = runtime.state.lock().expect("sync state");
                        let mut next = state.config.clone();
                        next.revocations.retain(|item| item != binding);
                        if next.save(&runtime.root).is_ok() { state.config = next; }
                        drop(state);
                        runtime.notify();
                    }
                    Signal::Manual => cleanup_at = Instant::now(),
                    Signal::Quota if connection.is_some() => runtime.notify(),
                    _ => {}
                }
                if let Some(conn) = &mut connection { conn.signal(&signal); }
            }
        }
    }
}

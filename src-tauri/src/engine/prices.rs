use std::{env, fs, path::Path, process::{Command, Stdio}, sync::{atomic::AtomicBool, Arc}, time::Duration};

use serde::Deserialize;

use crate::{pricing::{Pricing, CHECK_INTERVAL}, proxy};
use super::{run_scan, Period, Summary, Work, Worker};

const RETRY: Duration = Duration::from_secs(60 * 60);

#[derive(Deserialize)]
struct Refresh
{
    sources: Vec<Source>,
}

#[derive(Deserialize)]
struct Source
{
    source: String,
    models: usize,
    error: Option<String>,
}

fn proxy_url(raw: &str) -> String
{
    let raw = raw.trim();
    let url = if raw.contains("://") { raw.to_owned() } else { format!("http://{raw}") };
    // Tokscale 4.23 cannot speak SOCKS. Local mixed proxies also accept HTTP CONNECT
    // on the same port. Never bypass the proxy or forward SOCKS credentials this way.
    if let Ok(parsed) = tauri::Url::parse(&url)
    {
        if matches!(parsed.scheme(), "socks5" | "socks5h") && parsed.username().is_empty() && parsed.password().is_none()
            && matches!(parsed.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")) && parsed.port().is_some()
        {
            if let Some((_, endpoint)) = url.split_once("://") { return format!("http://{endpoint}"); }
        }
    }
    url
}

pub(super) fn download(scanner: &Path, staging: &Path, stopped: &AtomicBool) -> Option<Pricing>
{
    // Refresh fetches three catalogs. Isolate its writes from the active offline scanner.
    let mut command = Command::new(scanner);
    command.args(["pricing", "refresh", "--json", "--no-spinner"])
        .env("TOKSCALE_CONFIG_DIR", staging).env("TOKSCALE_RECOVERY_DISABLE", "1")
        .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let settings = proxy::current().unwrap_or_default();
    let route = if !settings.proxy_url.is_empty()
    {
        command.env("NO_PROXY", settings.no_proxy);
        Some(settings.proxy_url)
    }
    else
    {
        ["TOKEN_MONITOR_LITE_PROXY_SERVER", "HTTPS_PROXY", "ALL_PROXY"].into_iter()
            .find_map(|var| env::var(var).ok().filter(|v| !v.trim().is_empty()))
    };
    if let Some(route) = route { command.env("HTTPS_PROXY", proxy_url(&route)); }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::{BELOW_NORMAL_PRIORITY_CLASS, CREATE_NO_WINDOW};
        command.creation_flags(BELOW_NORMAL_PRIORITY_CLASS | CREATE_NO_WINDOW);
    }
    let report: Refresh = run_scan(command, stopped).ok()?;
    let source = report.sources.iter().find(|s| s.source == "litellm" && s.error.is_none() && s.models > 0)?;
    let bytes = fs::read(Pricing::path(staging)).ok()?;
    Pricing::downloaded(&bytes, source.models)
}

impl<F: Fn(Period, u64, Option<Summary>)> Worker<F>
{
    pub(super) fn apply_prices(&mut self, next: Option<Arc<Pricing>>, work: &mut Work) -> Duration
    {
        let Some(next) = next else
        {
            self.log.write(format_args!("pricing refresh result=failed stage=download_or_validate"));
            return RETRY;
        };
        if next.save(&self.config).is_err()
        {
            self.log.write(format_args!("pricing refresh result=failed stage=save"));
            return RETRY;
        }
        if next.revision == self.prices.revision
        {
            self.log.write(format_args!("pricing refresh result=unchanged"));
            return CHECK_INTERVAL;
        }
        self.prices = next;
        self.samples.prices_changed(self.prices.clone());
        self.refresh_priced_periods(work);
        self.log.write(format_args!("pricing refresh result=updated repricing=scheduled"));
        CHECK_INTERVAL
    }

    pub(super) fn refresh_priced_periods(&self, work: &mut Work)
    {
        work.scan(Period::Today);
        match self.cache.cached_periods()
        {
            Ok(periods) => { for period in periods { work.scan(period); } }
            Err(_) => self.log.write(format_args!("pricing refresh result=failed stage=cached_periods")),
        }
    }
}

#[cfg(test)]
mod tests
{
    use super::*;

    #[test]
    fn mixed_local_proxy_keeps_the_endpoint_and_other_proxies_are_unchanged()
    {
        assert_eq!(proxy_url("socks5://127.0.0.1:1234"), "http://127.0.0.1:1234");
        assert_eq!(proxy_url("localhost:8080"), "http://localhost:8080");
        for raw in ["https://example.test:8080", "socks5h://remote.test:1200", "socks5://user@localhost:1200"]
        {
            assert_eq!(proxy_url(raw), raw);
        }
    }

    #[test]
    fn refresh_keeps_good_cache_on_failure_and_only_queues_scans_for_new_prices()
    {
        use super::super::{AppLog, Cache, Job, PreferencesStore, Sources, UsageSignal};

        let root = std::env::temp_dir().join(format!("lite-price-schedule-{}", std::process::id()));
        let config = root.join("tokscale");
        let file = root.join("usage-v1.sqlite");
        let table = |time, rate| Arc::new(Pricing::parse(serde_json::json!({
            "timestamp":time, "data":{"gpt-test":{"input_cost_per_token":rate}}
        }).to_string().as_bytes()).unwrap());
        let initial = table(10, 1.0);
        initial.save(&config).unwrap();
        let cache = Cache::new(file.clone()).unwrap();
        rusqlite::Connection::open(&file).unwrap().execute_batch(
            "INSERT INTO snapshots VALUES ('week','example',1),('activity','example',1)"
        ).unwrap();
        let (signals, receiver) = std::sync::mpsc::channel();
        let mut worker = Worker {
            log: Arc::new(AppLog::default()), cache, sources: Sources::from_home(Some(root.clone())),
            config: config.clone(), scanner: Default::default(), prices: initial.clone(),
            preferences: Arc::new(PreferencesStore::load(&root)), watching: Arc::default(), sync_live: Arc::default(),
            signals, tray: Arc::default(), samples: UsageSignal::disconnected(), receiver, progress: Arc::default(),
            stopped: Arc::default(), changed: |_, _, _| {},
        };
        let mut work = Work::new();
        assert_eq!(worker.apply_prices(None, &mut work), RETRY);
        assert_eq!(Pricing::open(&config).unwrap().revision, initial.revision);
        assert_eq!(worker.apply_prices(Some(table(20, 1.0)), &mut work), CHECK_INTERVAL);
        assert!(work.jobs.is_empty());
        assert_eq!(Pricing::open(&config).unwrap().next_check(20), CHECK_INTERVAL);
        assert_eq!(worker.apply_prices(Some(table(30, 2.0)), &mut work), CHECK_INTERVAL);
        assert_ne!(worker.prices.revision, initial.revision);
        assert_eq!(worker.prices.revision, Pricing::open(&config).unwrap().revision);
        assert!(matches!(work.jobs.pop_front(), Some(Job::Scan(Period::Today))));
        assert!(matches!(work.jobs.pop_front(), Some(Job::Scan(Period::Week))));
        assert!(work.jobs.is_empty());
        drop(worker);
        fs::remove_file(Pricing::path(&config)).unwrap();
        fs::remove_dir(config.join("cache")).unwrap();
        fs::remove_dir(config).unwrap();
        let wal = root.join("usage-v1.sqlite-wal");
        if wal.exists() { fs::remove_file(wal).unwrap(); }
        let shm = root.join("usage-v1.sqlite-shm");
        if shm.exists() { fs::remove_file(shm).unwrap(); }
        fs::remove_file(file).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    #[ignore = "requires the bundled Tokscale and internet access"]
    fn live_price_refresh()
    {
        let root = std::env::temp_dir().join(format!("lite-price-refresh-{}", std::process::id()));
        let scanner = Path::new(env!("CARGO_MANIFEST_DIR")).join("../vendor/tokscale.exe");
        let staging = root.join("refresh");
        let next = download(&scanner, &staging, &AtomicBool::new(false)).expect("Tokscale pricing refresh");
        next.save(&root).unwrap();
        let cached = Pricing::open(&root).unwrap();
        assert_eq!(next.revision, cached.revision);
        assert!(cached.next_check(chrono::Utc::now().timestamp() as u64) > Duration::ZERO);
        for (provider, model) in [("openai", "gpt-6.3-astra"), ("openai", "gpt-6.3-astra-xhigh"),
            ("anthropic", "claude-opus-4.6-thinking"), ("gemini", "gemini-4-neon-control"),
            ("gemini", "gemini-4-hydrogen-tiered-high"), ("gemini", "gemini-4-helium")]
        {
            let counts = crate::model::TokenCounts { input: Some(1), output: Some(1), cache_read: Some(1), ..Default::default() };
            let (cost, missing) = cached.request_cost(provider, model, counts);
            assert!(!missing && cost.is_some_and(|value| value > 0.0), "{model}");
        }
        let cache = staging.join("cache");
        fs::remove_file(cache.join("pricing-litellm.json")).unwrap();
        fs::remove_file(cache.join("pricing-models-dev.json")).unwrap();
        fs::remove_file(cache.join("pricing-openrouter.json")).unwrap();
        fs::remove_dir(cache).unwrap();
        fs::remove_file(staging.join(".settings.lock")).unwrap();
        fs::remove_file(staging.join("settings.json")).unwrap();
        fs::remove_dir(staging).unwrap();
        fs::remove_file(Pricing::path(&root)).unwrap();
        fs::remove_dir(root.join("cache")).unwrap();
        fs::remove_dir(root).unwrap();
    }
}

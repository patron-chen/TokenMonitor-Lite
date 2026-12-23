use std::sync::Arc;

use crate::app_log::{AppLog, LOG_FILE};
use super::*;

const T: i64 = 1_800_000_000_000;
const HOUR: i64 = 3_600_000;

fn window(minutes: u64, end: i64) -> QuotaWindow
{
    QuotaWindow { group: String::new(), minutes: Some(minutes), remaining: 80.0, resets_at: Some(end), forecast_reset_at: None, forecast: None }
}

fn reading(at: i64, remaining: f64, end: i64) -> Reading
{
    Reading { at, value: remaining, reset_at: Some(end) }
}

fn request(at: i64, tokens: u64, usd: f64) -> Request
{
    Request { at, amount: Amount { tokens, usd: Some(usd), missing: false }, model: None, speed_factor: 1.0 }
}

fn unpriced(at: i64, tokens: u64) -> Request
{
    Request { amount: Amount { tokens, usd: None, missing: true }, ..request(at, tokens, 0.0) }
}

fn ledger(events: Vec<Request>, through: i64) -> Ledger
{
    Ledger { since: T - RETENTION_MS, through, groups: HashMap::from([(String::new(), events)]), ..Ledger::default() }
}

#[test]
fn mixed_prices_only_project_complete_requests_and_list_missing_models_per_group()
{
    let end = T + HOUR;
    let readings = [reading(T, 90.0, end), reading(T + 5, 80.0, end)];
    for (tool, group) in [("codex", ""), ("antigravity", "Claude/GPT")]
    {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(index::SCHEMA).unwrap();
        db.execute_batch("CREATE TABLE quota_profiles(tool TEXT,at INTEGER,plan TEXT,account TEXT)").unwrap();
        db.execute("INSERT INTO forecast_scans VALUES (?1,?2)", params![tool, T + 5]).unwrap();
        let excluded = if tool == "codex" { "codex-auto-review" } else { "gemini-other" };
        for (n, model, usd, missing) in [(1, "gpt-known", Some(1.0), false), (2, "GPT-New", None, true),
            (3, "claude-new", Some(0.5), true), (4, "gpt-new", None, true), (5, excluded, None, true)]
        {
            db.execute("INSERT INTO forecast_requests VALUES (?1,'local',?2,?3,?4,1000,?5,?6)",
                params![tool,n.to_string(),T+n,model,usd,missing]).unwrap();
        }
        let windows = [300, 10_080].map(|minutes| QuotaWindow { group: group.into(), ..window(minutes, end) });
        let provider = ToolQuota { tool, plan: None, account: None, sync_account: None, source: None,
            observed_at: T + 5, windows: windows.to_vec(), balances: vec![], banked_reset: None };
        let data = Ledger::load(&db, &provider, T + 5).unwrap().unwrap();
        for selected in &windows
        {
            let f = estimate(tool, selected, T + 5, &readings, &data, T + 5).unwrap();
            assert_eq!((f.total_tokens, f.remaining_tokens), (Some(40_000), Some(32_000)));
            assert_eq!((f.total_usd, f.remaining_usd, f.used_usd), (Some(10.0), Some(8.0), Some(1.5)));
            assert_eq!(f.missing_price_models, ["claude-new", "gpt-new"]);
        }
    }
}

#[test]
fn pairs_plateau_usage_in_both_windows_and_keeps_hover_totals_independent_of_the_first_sample()
{
    let now = T + HOUR;
    let ledger = ledger(vec![request(T, 125, 0.01), request(T + 300, 80_000, 0.7),
        request(T + 700, 120_000, 1.1), request(T + 1500, 300, 0.09)], now);
    for (minutes, drop, tokens, usd) in [(300, 10.0, 2_000_000, 18.0), (10_080, 5.0, 4_000_000, 36.0)]
    {
        let end = T + 2 * HOUR;
        let points = [reading(T, 85.0, end), reading(T + 400, 85.0, end), reading(T + 900, 85.0 - drop, end)];
        let f = estimate("codex", &window(minutes, end), points[2].at, &points, &ledger, now).unwrap();
        assert_eq!((f.basis, f.total_tokens, f.used_tokens), ("current", Some(tokens), Some(200_425)));
        assert!((f.total_usd.unwrap() - usd).abs() < 1e-9);
        assert!((f.used_usd.unwrap() - 1.90).abs() < 1e-9);
    }
}

#[test]
fn antigravity_calibrates_rebounds_with_net_points_and_all_requests()
{
    let end = T + 2 * HOUR;
    let points = [reading(T, 80.0, end), reading(T + 1000, 76.0, end),
        reading(T + 2000, 78.0, end), reading(T + 3000, 74.0, end)];
    let now = points[3].at;
    let data = ledger((1..=3).map(|n| request(T + n * 1000, 40_000, 0.04)).collect(), now);
    for minutes in [300, 10_080]
    {
        let mut selected = window(minutes, end);
        selected.remaining = points[3].value;
        let forecast = estimate("antigravity", &selected, now, &points, &data, now).unwrap();
        assert_eq!((forecast.basis, forecast.used_tokens, forecast.total_tokens, forecast.remaining_tokens),
            ("current", Some(120_000), Some(2_000_000), Some(1_480_000)));
        assert!((forecast.total_usd.unwrap() - 2.0).abs() < 1e-9);
        assert!((forecast.remaining_usd.unwrap() - 1.48).abs() < 1e-9);
        let codex = estimate("codex", &selected, now, &points, &data, now).unwrap();
        assert_eq!((codex.total_tokens, codex.remaining_tokens), (Some(1_000_000), Some(740_000)));
    }
}

#[test]
fn antigravity_repeated_rebounds_count_as_one_sample()
{
    let end = T + 2 * HOUR;
    let percentages = [97.424, 95.739, 96.335, 95.634, 96.335, 95.913];
    let points = percentages.iter().enumerate().map(|(n, &pct)| reading(T + n as i64 * 1000, pct, end));
    let data = ledger([1_558_900, 101_250, 500_000, 107_500, 669_350].into_iter().enumerate()
        .map(|(n, tokens)| request(T + (n as i64 + 1) * 1000, tokens, 0.0)).collect(), T + 5000);
    let samples = calibration_samples(points, &data, "", 5 * HOUR, end - 5 * HOUR, true);
    let [sample] = samples.as_slice() else { panic!("expected a single calibration sample") };
    assert!((sample.drop() - 1.511).abs() < 1e-9);
    let work = Workload::from_requests(data.events("", sample.first, sample.last.at).iter());
    assert_eq!((work.calls, work.amount.tokens), (5, 2_937_000));
}

#[test]
fn antigravity_rebounds_stop_at_unmatched_drops_gaps_and_refills()
{
    let end = T + 2 * HOUR;
    let points = [80.0, 76.0, 78.0, 75.0, 73.0, 70.0, 100.0, 94.0].into_iter().enumerate()
        .map(|(n, pct)| reading(T + n as i64 * 1000, pct, end)).collect::<Vec<_>>();
    let mut data = ledger([1, 2, 3, 5, 7].into_iter().map(|n| request(T + n * 1000, 1000, 0.0)).collect(), T + 7000);
    let ranges = |data: &Ledger| calibration_samples(points.iter().copied(), data, "", 5 * HOUR, end - 5 * HOUR, true)
        .into_iter().map(|sample| (sample.first, sample.last.at, sample.drop())).collect::<Vec<_>>();
    assert_eq!(ranges(&data), [(T + 1, T + 3000, 5.0), (T + 4001, T + 5000, 3.0), (T + 6001, T + 7000, 6.0)]);
    data.gaps.push((T + 2500, T + 2500));
    assert_eq!(ranges(&data), [(T + 1, T + 2000, 2.0), (T + 4001, T + 5000, 3.0), (T + 6001, T + 7000, 6.0)]);
}

#[test]
fn new_cycle_uses_only_previous_valid_intervals_until_it_has_five_points()
{
    // This older cycle can still calibrate a rate but is outside the seven-day weighting period.
    let old = T - 8 * 24 * HOUR;
    let end = T + 5 * HOUR;
    let rows = [reading(old, 80.0, old + 5 * HOUR), reading(old + HOUR, 70.0, old + 5 * HOUR), reading(T, 100.0, end),
        reading(T + HOUR, 98.0, end), reading(T + 2 * HOUR, 95.0, end)];
    let mut data = ledger(vec![unpriced(old + 1, 10_000), request(old + HOUR, 40_000, 0.3), request(T + HOUR, 1000, 0.01),
        request(T + 2 * HOUR, 4000, 0.04)], T + HOUR);
    let mut selected = window(300, end);
    selected.remaining = rows[3].value;
    let historic = estimate("codex", &selected, rows[3].at, &rows, &data, data.through).unwrap();
    // Only the remaining 98% uses the historical rate. Keep the 1,000 tokens already spent.
    assert_eq!((historic.basis, historic.total_tokens, historic.remaining_tokens, historic.used_tokens),
        ("history", Some(491_000), Some(490_000), Some(1000)));
    assert!((historic.total_usd.unwrap() - 2.95).abs() < 1e-9);
    assert_eq!(historic.missing_price_models, ["unknown"]);
    data.through += HOUR;
    selected.remaining = rows[4].value;
    let current = estimate("codex", &selected, rows[4].at, &rows, &data, data.through).unwrap();
    assert_eq!((current.basis, current.total_tokens, current.remaining_tokens, current.used_tokens),
        ("current", Some(100_000), Some(95_000), Some(5000)));
    assert!(current.missing_price_models.is_empty());
    assert!(estimate("codex", &selected, rows[4].at, &rows, &data, end).is_none());
    data.since = T;
    let new_account = estimate("codex", &selected, rows[3].at, &rows[..4], &data, data.through).unwrap();
    assert_eq!(new_account.basis, "insufficient");
}

#[test]
fn floating_full_windows_missing_prices_gaps_and_refills_are_distinct()
{
    let end = T + 5 * HOUR;
    let rows = [reading(T - 4000, 100.0, end - 4000), reading(T - 2000, 100.0, end - 2000),
        reading(T + 2000, 93.0, end), reading(T + 3000, 100.0, end), reading(T + 4000, 90.0, end)];
    let mut data = ledger(vec![unpriced(T, 7000), request(T+4000, 1200, 0.2)], T+2000);
    let first = estimate("antigravity", &window(300, end), rows[2].at, &rows, &data, data.through).unwrap();
    assert_eq!((first.total_tokens, first.total_usd, first.used_usd, first.missing_price), (Some(100_000), None, None, true));
    assert!(first.remaining_tokens.is_some() && first.remaining_usd.is_none());
    assert_eq!(first.missing_price_models, ["unknown"]);
    data.through += 2000;
    let refill = estimate("antigravity", &window(300, end), rows[4].at, &rows, &data, data.through).unwrap();
    assert_eq!((refill.used_tokens, refill.total_tokens, refill.total_usd), (Some(1200), Some(12_000), Some(2.0)));
    assert!(refill.missing_price_models.is_empty());
    data.gaps.push((T, T+4000));
    let partial = estimate("antigravity", &window(300, end), rows[4].at, &rows, &data, data.through).unwrap();
    assert!(partial.partial && partial.total_tokens.is_none());
}

#[test]
fn crossing_midnight_and_depleting_a_window_preserves_both_sides_of_midnight()
{
    let midnight = chrono::DateTime::parse_from_rfc3339("2026-11-21T00:00:00+08:00").unwrap().timestamp_millis();
    let end = midnight + HOUR;
    let data = Ledger { since: midnight - RETENTION_MS, through: midnight + 500,
        groups: HashMap::from([(String::new(), vec![request(end - 5 * HOUR - 1, 1000, 2.0),
            request(midnight - 200, 3000, 0.3), request(midnight + 100, 7000, 0.7)])]), ..Ledger::default() };
    let points = [reading(midnight - 500, 10.0, end), reading(midnight + 200, 0.0, end)];
    let mut depleted = window(300, end);
    depleted.remaining = 0.0;
    let f = estimate("codex", &depleted, points[1].at, &points, &data, data.through).unwrap();
    assert_eq!((f.used_tokens, f.used_usd, f.total_tokens, f.total_usd), (Some(10_000), Some(1.0), Some(100_000), Some(10.0)));
    assert_eq!((f.remaining_tokens, f.remaining_usd), (Some(0), Some(0.0)));
    let fresh = window(300, end + 5 * HOUR);
    let f = estimate("codex", &fresh, end, &points, &data, end).unwrap();
    assert_eq!((f.basis, f.used_tokens, f.total_tokens), ("history", None, Some(100_000)));
}

#[test]
fn groups_unknown_models_and_account_boundaries_are_isolated()
{
    let groups = ["Gemini", "Gemini 4 Argon", "Claude/GPT"].map(String::from);
    assert_eq!(model_group("antigravity", "gemini-4-argon", &groups), Some("Gemini 4 Argon"));
    assert_eq!(model_group("antigravity", "gemini-3.5-flash", &groups), Some("Gemini"));
    assert_eq!(model_group("antigravity", "claude-opus", &groups), Some("Claude/GPT"));
    assert_eq!(model_group("antigravity", "auto", &groups), None);
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch("CREATE TABLE quota_profiles(tool TEXT,at INTEGER,plan TEXT,account TEXT,PRIMARY KEY(tool,at))").unwrap();
    for (at, plan, account) in [(1, Some("pro"), Some("a")), (2, Some("pro"), None),
        (3, None, Some("b")), (4, Some("pro"), Some("b")), (5, Some("plus"), Some("b"))]
    {
        quota_history::store_profile(&db, "codex", at, plan, account).unwrap();
        assert_eq!(scope_start(&db, "codex", 0).unwrap(), match at { 1 | 2 => 0, 3 | 4 => 3, _ => 5 });
    }
}

#[test]
fn manual_reset_relearns_from_new_pairs_and_keeps_all_cycle_usage()
{
    let end = T + 5 * HOUR;
    let mut selected = window(300, end);
    selected.forecast_reset_at = Some(T + 2000);
    let points = [reading(T - 4 * HOUR, 80.0, T), reading(T - 3 * HOUR, 70.0, T),
        reading(T, 90.0, end), reading(T + 1000, 80.0, end), reading(T + 3000, 60.0, end),
        reading(T + 4000, 58.0, end), reading(T + 5000, 55.0, end)];
    let mut data = ledger(vec![request(T - 3 * HOUR, 50_000, 0.5),
        unpriced(T + 700, 90_000),
        request(T + 2500, 30_000, 0.3), request(T + 4000, 2000, 0.04), request(T + 5000, 3000, 0.06)], T + 4000);
    let early = estimate("codex", &selected, data.through, &points, &data, data.through).unwrap();
    assert_eq!((early.basis, early.total_tokens, early.used_tokens), ("insufficient", None, Some(122_000)));
    data.through = T + 5000;
    selected.remaining = points[6].value;
    let ready = estimate("codex", &selected, data.through, &points, &data, data.through).unwrap();
    assert_eq!((ready.basis, ready.used_tokens, ready.remaining_tokens, ready.total_tokens),
        ("current", Some(125_000), Some(55_000), Some(180_000)));
    assert!(ready.weighting.is_none());
    assert!(ready.missing_price && (ready.used_usd.unwrap() - 0.4).abs() < 1e-9);
    assert!(ready.missing_price_models.is_empty());
    assert!((ready.total_usd.unwrap() - 2.0).abs() < 1e-9);
}

#[test]
fn reset_persists_for_only_the_selected_tool_group_and_duration()
{
    use crate::{quota::{Providers, QuotaCache, QuotaRefresh, Quotas}, settings::QuotaSettings};
    use std::fs;

    let now = chrono::Utc::now().timestamp_millis();
    let root = std::env::temp_dir().join(format!("lite-forecast-reset-{}-{now}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let tools = ToolSelection { codex: true, antigravity: true, dsh: false };
    let db = QuotaHistory::new(&root).connection().unwrap();
    db.execute_batch(index::SCHEMA).unwrap();
    for (tool, model) in [("codex", "gpt"), ("antigravity", "gemini-pro"), ("antigravity", "claude-opus")]
    {
        db.execute("INSERT OR REPLACE INTO forecast_scans VALUES (?1,?2)", params![tool,now]).unwrap();
        db.execute("INSERT INTO forecast_requests VALUES (?1,'test',?2,?3,?2,1000,1,0)", params![tool,model,now-1000]).unwrap();
    }
    let refresh = |cache: &QuotaCache| {
        let provider = |tool, groups: &[&str]| {
            let mut windows = Vec::new();
            for group in groups
            {
                for minutes in [300, 10_080]
                {
                    let mut w = window(minutes, now + HOUR);
                    w.group = (*group).to_owned();
                    windows.push(w);
                }
            }
            ToolQuota { tool, plan: None, account: None, sync_account: None, source: None,
                observed_at: now, windows, balances: vec![], banked_reset: None }
        };
        let codex = provider("codex", &[""]);
        let ag = provider("antigravity", &["Gemini", "Claude/GPT"]);
        let mut samples = Vec::new();
        for mut baseline in [codex.clone(), ag.clone()]
        {
            baseline.observed_at = now - 2000;
            for w in &mut baseline.windows { w.remaining += 10.0; }
            baseline.samples(&mut samples);
        }
        cache.refresh(QuotaSettings { tools, ..QuotaSettings::default() }, QuotaRefresh::Panel,
            || (Some(codex), Providers { antigravity: Some(ag), ..Providers::default() }, samples))
    };
    let check = |snapshot: &Quotas, after_reset| {
        assert_eq!(snapshot.tools.iter().map(|p| p.windows.len()).sum::<usize>(), 6);
        for p in &snapshot.tools
        {
            for w in &p.windows
            {
                let selected = after_reset && p.tool == "antigravity" && w.group == "Gemini" && w.minutes == Some(10_080);
                let f = w.forecast.as_ref().unwrap();
                assert_eq!(w.forecast_reset_at.is_some(), selected);
                assert_eq!((f.used_tokens, f.used_usd), (Some(1000), Some(1.0)));
                assert_eq!((f.total_tokens, f.total_usd), ((!selected).then_some(10_000), (!selected).then_some(10.0)));
                assert_eq!((f.remaining_tokens, f.remaining_usd), ((!selected).then_some(8000), (!selected).then_some(8.0)));
            }
        }
    };
    let key = QuotaKey::Window { tool: "antigravity".into(), group: "Gemini".into(), minutes: Some(10_080) };
    let log = Arc::new(AppLog::new(&root));
    let cache = QuotaCache::new(&root, log.clone());
    check(&refresh(&cache), false);
    let history = quota_history::read(&db, &key, now).unwrap();
    check(&cache.reset_forecast(&key, tools).unwrap(), true);
    check(&cache.cached(tools).unwrap(), true);
    check(&refresh(&QuotaCache::new(&root, log)), true);
    let after = quota_history::read(&db, &key, now).unwrap();
    assert_eq!(history.len(), 2);
    assert!(history.iter().map(|p| (p.at, p.value, p.reset_at)).eq(after.iter().map(|p| (p.at, p.value, p.reset_at))));
    drop(db);
    fs::remove_file(root.join("quota-history.sqlite")).unwrap();
    fs::remove_file(root.join("logs").join(LOG_FILE)).unwrap();
    fs::remove_dir(root.join("logs")).unwrap();
    fs::remove_dir(root).unwrap();
}

#[test]
fn repricing_cached_counts_updates_both_windows_without_rereading_a_rollout()
{
    let mut db = Connection::open_in_memory().unwrap();
    db.execute_batch(index::SCHEMA).unwrap();
    db.execute("INSERT INTO forecast_requests VALUES ('codex','gone','a',?1,'gpt-test',1000,NULL,1)", [T]).unwrap();
    db.execute("INSERT INTO forecast_request_counts VALUES ('codex','a',?1,'gpt-test',400,100,300,150,50)", [T]).unwrap();
    let price = |input| Pricing::parse(serde_json::json!({
        "timestamp": 10, "data": {"gpt-test": {
            "input_cost_per_token": input, "output_cost_per_token": 0.002,
            "cache_read_input_token_cost": 0.0001, "cache_creation_input_token_cost": 0.003
        }}
    }).to_string().as_bytes()).unwrap();
    for (rate, expected) in [(0.001, 1.18), (0.002, 1.58)]
    {
        let prices = price(rate);
        let tx = db.transaction().unwrap();
        assert_eq!(index::reprice(&tx, &prices).unwrap(), 1);
        assert_eq!(index::reprice(&tx, &prices).unwrap(), 0);
        tx.commit().unwrap();
        let amount: f64 = db.query_row("SELECT usd FROM forecast_requests WHERE missing=0 AND tokens=1000",
            [], |row| row.get(0)).unwrap();
        assert!((amount - expected).abs() < 1e-9);
        for minutes in [300, 10_080]
        {
            let end = T + HOUR;
            let readings = [reading(T - 1, 90.0, end), reading(T + 1, 80.0, end)];
            let log = ledger(vec![request(T, 1000, amount)], T+1);
            let f = estimate("codex", &window(minutes, end), T+1, &readings, &log, T+1).unwrap();
            assert!((f.total_usd.unwrap() - expected * 10.0).abs() < 1e-9);
            assert!((f.remaining_usd.unwrap() - expected * 8.0).abs() < 1e-9);
        }
    }
}

#[test]
fn cached_aliases_restore_both_windows_for_codex_and_each_antigravity_group()
{
    let prices = Pricing::bundled();
    for (tool, group, model, rates) in [
        ("codex", "", "gpt-6.3-astra-xhigh", (8.0, 40.0, 0.4)),
        ("antigravity", "Gemini", "gemini-4-helium", (1.5, 7.5, 0.075)),
        ("antigravity", "Claude/GPT", "claude-opus-4.6-thinking", (5.0, 25.0, 0.5)),
        ("antigravity", "Claude/GPT", "gpt-5.4-mini-high", (0.75, 4.5, 0.075)),
    ]
    {
        let (input, output, cached) = rates;
        let expected = (400.0 * input + 150.0 * output + 450.0 * cached) / 1e6;
        check_alias_forecast(&prices, tool, group, model, expected);
    }
}

#[test]
fn refreshed_helium_rates_restore_both_windows_without_an_eap_quote()
{
    // Use different rates from the snapshot to catch a stale bundled fallback.
    let prices = Pricing::downloaded(br#"{"timestamp":100,"data":{
        "gemini/gemini-helium":{"input_cost_per_token":2e-6,"output_cost_per_token":8e-6,"cache_read_input_token_cost":1e-7}
    }}"#, 1).unwrap();
    check_alias_forecast(&prices, "antigravity", "Gemini", "gemini-4-helium", 0.002045);
}

fn check_alias_forecast(prices: &Pricing, tool: &'static str, group: &str, model: &str, expected: f64)
{
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(index::SCHEMA).unwrap();
    db.execute_batch("CREATE TABLE quota_profiles(tool TEXT,at INTEGER,plan TEXT,account TEXT)").unwrap();
    db.execute("INSERT INTO forecast_scans VALUES (?1,?2)", params![tool, T + 1]).unwrap();
    db.execute("INSERT INTO forecast_requests VALUES (?1,'gone','a',?2,?3,1000,NULL,1)", params![tool,T,model]).unwrap();
    db.execute("INSERT INTO forecast_request_counts VALUES (?1,'a',?2,?3,400,100,450,0,50)", params![tool,T,model]).unwrap();
    let end = T + HOUR;
    let readings = [reading(T - 1, 90.0, end), reading(T + 1, 80.0, end)];
    let windows = [300, 10_080].map(|minutes| QuotaWindow { group: group.into(), ..window(minutes, end) });
    let provider = ToolQuota { tool, plan: None, account: None, sync_account: None, source: None,
        observed_at: T + 1, windows: windows.to_vec(), balances: vec![], banked_reset: None };
    for priced in [false, true]
    {
        if priced
        {
            assert_eq!(index::reprice(&db, prices).unwrap(), 1);
            assert_eq!(index::reprice(&db, prices).unwrap(), 0);
        }
        let data = Ledger::load(&db, &provider, T + 1).unwrap().unwrap();
        for selected in &windows
        {
            let forecast = estimate(tool, selected, T + 1, &readings, &data, T + 1).unwrap();
            assert_eq!(forecast.total_tokens, Some(10_000));
            assert_eq!(forecast.missing_price, !priced);
            if priced { assert!(forecast.missing_price_models.is_empty()); }
            else { assert_eq!(forecast.missing_price_models, [model]); }
            assert_eq!(forecast.total_usd.is_some(), priced);
            if priced
            {
                assert!((forecast.total_usd.unwrap() - expected * 10.0).abs() < 1e-9);
                assert!((forecast.remaining_usd.unwrap() - expected * 8.0).abs() < 1e-9);
            }
        }
    }
}

#[test]
fn archived_codex_requests_survive_restart_and_duplicate_active_rollouts()
{
    use std::fs;
    use chrono::Utc;
    use serde_json::json;
    use crate::{quota::{QuotaCache, QuotaRefresh}, settings::QuotaSettings};

    let now = Utc::now().timestamp_millis();
    let root = std::env::temp_dir().join(format!("lite-quota-forecast-{}-{now}", std::process::id()));
    let sources = Sources::from_home(Some(root.clone()));
    let active = sources.codex_sessions();
    let archive = sources.codex_root().join("archived_sessions");
    fs::create_dir_all(&active).unwrap();
    fs::create_dir_all(&archive).unwrap();
    let name = "rollout-forecast-fixture.jsonl";
    let archived = archive.join(format!("{name}.zst"));
    let live = active.join(name);
    let at = now - HOUR;
    let usage = json!({"input_tokens":180_000,"cached_input_tokens":30_000,"output_tokens":20_000,"reasoning_output_tokens":5_000});
    let limits = |five, week| json!({"limit_id":"codex","plan_type":"plus",
        "primary":{"window_minutes":300,"used_percent":five,"resets_at":at+4*HOUR},
        "secondary":{"window_minutes":10080,"used_percent":week,"resets_at":at+72*HOUR}});
    let lines = [
        json!({"type":"turn_context","timestamp":at,"payload":{"model":"gpt-6.3-astra","service_tier":"priority"}}),
        json!({"type":"event_msg","timestamp":at,"payload":{"type":"token_count","rate_limits":limits(5,10)}}),
        json!({"type":"token_usage_record","timestamp":at+500,"payload":{"response_id":"forecast-response","service_tier":"ultrafast","usage":usage}}),
        json!({"type":"event_msg","timestamp":at+500,"payload":{"type":"token_count","rate_limits":limits(5,10),
            "info":{"total_token_usage":usage,"last_token_usage":usage}}}),
        json!({"type":"turn_context","timestamp":at+600,"payload":{"model":"gpt-6.3-astra"}}),
        json!({"type":"token_usage_record","timestamp":at+700,"payload":{"response_id":"next-response","usage":usage}}),
        json!({"type":"event_msg","timestamp":at+800,"payload":{"type":"token_count","rate_limits":limits(15,15)}}),
    ].map(|row| row.to_string()).join("\n");
    fs::write(&archived, zstd::stream::encode_all(lines.as_bytes(), 1).unwrap()).unwrap();
    {
        // Simulate an upgrade with an unchanged archive and an old copy at a vanished path.
        let mut db = QuotaHistory::new(&root).connection().unwrap();
        db.execute_batch(index::SCHEMA).unwrap();
        let old = serde_json::from_str(r#"{"timestamp":1,"data":{}}"#).unwrap();
        index::sync(&mut db, &sources, "codex", &old, now, &AtomicBool::new(false)).unwrap();
        let copies = db.execute("INSERT INTO forecast_requests
            SELECT tool,'old',event,at,model,tokens,usd,missing FROM forecast_requests WHERE missing=1", []).unwrap();
        assert_eq!(copies, 2);
    }
    let tools = ToolSelection { codex: true, antigravity: false, dsh: false };
    let settings = QuotaSettings { tools, ..QuotaSettings::default() };
    for pass in 0..3
    {
        if pass == 2 { fs::write(&live, &lines).unwrap(); }
        let cache = QuotaCache::new(&root, Arc::new(AppLog::new(&root)));
        cache.sample_local(&sources, tools, "test", true, &Pricing::bundled());
        let snapshot = cache.read(&sources, settings, QuotaRefresh::Panel);
        let values = &snapshot.tools[0].windows;
        assert_eq!(values.len(), 2);
        let db = QuotaHistory::new(&root).connection().unwrap();
        let missing: usize = db.query_row("SELECT COUNT(*) FROM forecast_requests WHERE missing=1 OR usd IS NULL",
            [], |row| row.get(0)).unwrap();
        assert_eq!(missing, 0);
        let tiers: (usize, usize) = db.query_row("SELECT COUNT(*),COUNT(CASE WHEN tier='ultrafast' THEN 1 END)
            FROM forecast_request_tiers", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        let copies = if pass == 2 { 2 } else { 1 };
        assert_eq!(tiers, (copies, copies)); // The next turn did not specify a tier.
        for (row, factor) in values.iter().zip([10,20])
        {
            let f = row.forecast.as_ref().unwrap();
            assert_eq!((f.basis, f.used_tokens, f.total_tokens), ("current", Some(400_000), Some(400_000 * factor)));
            assert!(f.used_usd.unwrap() > 0.0 && (f.total_usd.unwrap() - f.used_usd.unwrap() * factor as f64).abs() < 1e-9);
        }
    }
    fs::remove_file(live).unwrap();
    fs::remove_file(archived).unwrap();
    fs::remove_file(root.join("quota-history.sqlite")).unwrap();
    fs::remove_file(root.join("logs").join(LOG_FILE)).unwrap();
    fs::remove_dir(root.join("logs")).unwrap();
    fs::remove_dir(active).unwrap();
    fs::remove_dir(archive).unwrap();
    fs::remove_dir(sources.codex_root()).unwrap();
    fs::remove_dir(root).unwrap();
}

fn two_model_history(duration: i64) -> (Vec<Reading>, Vec<Request>)
{
    let old = T - 8 * 24 * HOUR;
    let mut rows = vec![reading(old, 100.0, old + duration)];
    let mut history = Vec::new();
    // Model A gets 200 raw tokens per quota point, model B gets 40.
    for (i, model) in [0, 1, 0, 1, 0, 1, 0].into_iter().enumerate()
    {
        let time = old + (i + 1) as i64;
        let tokens = if model == 0 { 1000 } else { 200 };
        history.push(Request { model: Some(model), ..request(time, tokens, tokens as f64 / 1000.0) });
        rows.push(reading(time, 95.0 - 5.0 * i as f64, old + duration));
    }
    rows.push(reading(T, 100.0, T + duration));
    (rows, history)
}

fn two_model_ledger(events: Vec<Request>, now: i64) -> Ledger
{
    let mut data = ledger(events, now);
    data.models.identify("codex", "model-a", None);
    data.models.identify("codex", "model-b", None);
    data
}

#[test]
fn seven_day_mix_weights_tokens_instead_of_the_last_twenty_calls_in_either_window()
{
    for minutes in [300, 10_080]
    {
        let duration = minutes as i64 * 60_000;
        let end = T + duration;
        let (mut rows, history) = two_model_history(duration);
        for (model, remaining, total) in [(0, 99.0, 20_000), (1, 95.0, 4000)]
        {
            let now = T + 20;
            let mut events = history.clone();
            for time in T + 1..=now
            {
                events.push(Request { model: Some(model), ..request(time, 10, 0.01) });
            }
            let mut points = rows.clone();
            points.push(reading(now, remaining, end));
            let mut selected = window(minutes, end);
            selected.remaining = remaining;
            let mut data = two_model_ledger(events, now);
            let forecast = estimate("codex", &selected, now, &points, &data, now).unwrap();
            assert_eq!((forecast.used_tokens, forecast.total_tokens), (Some(200), Some(total)));
            assert!(forecast.weighting.is_some_and(|w| w.per_model && w.requests == 20));
            assert!((forecast.total_usd.unwrap() - total as f64 / 1000.0).abs() < 1e-8);

            // An unseen model can only use a pooled rate. A manual reset removes all older calibration.
            data.groups.get_mut("").unwrap().last_mut().unwrap().model = Some(2);
            let unknown = estimate("codex", &selected, now, &points, &data, now).unwrap();
            assert!(unknown.total_tokens.is_some() && !unknown.weighting.is_some_and(|w| w.per_model));
            data.groups.get_mut("").unwrap().last_mut().unwrap().model = Some(model);
            selected.forecast_reset_at = Some(T);
            assert!(!estimate("codex", &selected, now, &points, &data, now).unwrap().weighting.is_some_and(|w| w.per_model));
        }

        let mut events = history;
        events.push(Request { model: Some(0), ..request(T + 1, 1000, 1.0) });
        for time in T + 2..=T + 21
        {
            events.push(Request { model: Some(1), ..request(time, 10, 0.01) });
        }
        rows.extend([reading(T + 1, 95.0, end), reading(T + 21, 90.0, end)]);
        let mut selected = window(minutes, end);
        selected.remaining = 90.0;
        let mut data = two_model_ledger(events, T + 21);
        let switched = estimate("codex", &selected, data.through, &rows, &data, data.through).unwrap();
        // One large A call and twenty small B calls each account for five points of the ten-point mix.
        assert_eq!((switched.used_tokens, switched.total_tokens), (Some(1200), Some(12_000)));
        assert_eq!(switched.weighting, Some(Weighting { requests: 21, per_model: true,
            shares: vec![("model-a".into(), 5.0 / 6.0), ("model-b".into(), 1.0 / 6.0)] }));
        assert!((switched.total_usd.unwrap() - 12.0).abs() < 1e-8);
        assert_eq!(switched.remaining_tokens, Some(10_800));
        assert!((switched.remaining_usd.unwrap() - 10.8).abs() < 1e-8);

        // A component subtotal must not leak into either the recorded floor or the recent mix.
        for event in data.groups.get_mut("").unwrap().iter_mut().filter(|r| r.at > T + 11)
        {
            event.amount = Amount { tokens: 10, usd: Some(2.0), missing: true };
        }
        let mixed = estimate("codex", &selected, data.through, &rows, &data, data.through).unwrap();
        assert!((mixed.total_usd.unwrap() - 11.0).abs() < 1e-8);
        assert!((mixed.remaining_usd.unwrap() - 9.9).abs() < 1e-8);
        assert_eq!(mixed.missing_price_models, ["model-b"]);

        // All twenty B calls are unpriced. The older A call still contributes to the estimate.
        for event in data.groups.get_mut("").unwrap().iter_mut().filter(|r| r.at > T + 1)
        {
            event.amount = Amount { tokens: 10, usd: None, missing: true };
        }
        let partial = estimate("codex", &selected, data.through, &rows, &data, data.through).unwrap();
        assert_eq!((partial.total_tokens, partial.weighting), (Some(12_000), switched.weighting));
        assert_eq!((partial.total_usd, partial.remaining_usd), (Some(10.0), Some(9.0)));
    }
}

#[test]
fn rolling_week_keeps_previous_cycles_but_excludes_expired_free_and_unobserved_requests()
{
    for minutes in [300, 10_080]
    {
        let duration = minutes as i64 * 60_000;
        let end = T + duration;
        let now = T + HOUR;
        let cutoff = now - 7 * 24 * HOUR;
        let (mut rows, mut events) = two_model_history(duration);
        // The large A call is in the previous cycle, exactly at the rolling cutoff.
        events.extend([
            unpriced(cutoff - 1, 1_000_000),
            Request { model: Some(0), ..request(cutoff, 1000, 2.0) },
            Request { speed_factor: 0.0, ..unpriced(T - 1, 1_000_000) },
            Request { model: Some(1), ..request(T + 1, 100, 0.1) },
            Request { model: Some(1), ..request(T + 2, 100, 0.1) },
            Request { model: Some(1), ..request(now, 50_000, 50.0) },
        ]);
        rows.push(reading(T + 2, 95.0, end));
        let mut selected = window(minutes, end);
        selected.remaining = 95.0;
        let data = two_model_ledger(events, now);
        let f = estimate("codex", &selected, T + 2, &rows, &data, now).unwrap();
        assert!(f.weighting.is_some_and(|w| w.per_model && w.requests == 3));
        assert_eq!((f.remaining_tokens, f.total_tokens), (Some(11_400), Some(11_600)));
        assert!((f.remaining_usd.unwrap() - 20.9).abs() < 1e-8);
        assert!((f.total_usd.unwrap() - 21.1).abs() < 1e-8);
        assert!(f.missing_price_models.is_empty());

        let expired = estimate("codex", &selected, T + 2, &rows, &data, now + 1).unwrap();
        assert!(expired.weighting.is_none());
        assert_eq!(expired.total_tokens, Some(4000));
    }
}

#[test]
fn seven_day_group_rate_uses_only_paired_drops_and_keeps_previous_unpriced_models_visible()
{
    let end = T + 5 * HOUR;
    let now = T + HOUR;
    let readings = [
        reading(T - 4 * HOUR, 100.0, T), reading(T - 3 * HOUR, 90.0, T),
        reading(T, 100.0, end), reading(now, 90.0, end),
    ];
    let mut selected = window(300, end);
    selected.remaining = 90.0;
    let mut data = ledger(vec![
        Request { model: Some(0), ..unpriced(T - 3 * HOUR, 1000) },
        Request { model: Some(1), ..request(T + 1, 2000, 2.0) },
        Request { model: Some(1), ..request(T + 2, 1000, 1.0) },
    ], now);
    data.models.identify("antigravity", "gemini-new", None);
    data.models.identify("antigravity", "gemini-known", None);
    let f = estimate("antigravity", &selected, now, &readings, &data, now).unwrap();
    // 4,000 tokens for 20 points. Only the current cycle's 3,000 tokens count toward spent usage.
    assert_eq!(f.weighting, Some(Weighting { requests: 3, per_model: false,
        shares: vec![("gemini-known".into(), 0.75), ("gemini-new".into(), 0.25)] }));
    assert_eq!((f.used_tokens, f.remaining_tokens, f.total_tokens), (Some(3000), Some(18_000), Some(21_000)));
    assert_eq!((f.used_usd, f.remaining_usd, f.total_usd), (Some(3.0), Some(13.5), Some(16.5)));
    assert!(!f.missing_price);
    assert_eq!(f.missing_price_models, ["gemini-new"]);

    data.gaps.push((T - HOUR, T - HOUR));
    let gap = estimate("antigravity", &selected, now, &readings, &data, now).unwrap();
    assert!(gap.weighting.is_none() && gap.missing_price_models.is_empty());
    assert_eq!(gap.total_tokens, Some(30_000));
    data.gaps.clear();
    selected.forecast_reset_at = Some(T);
    let restarted = estimate("antigravity", &selected, now, &readings, &data, now).unwrap();
    assert!(restarted.weighting.is_none() && restarted.missing_price_models.is_empty());
    assert_eq!((restarted.total_tokens, restarted.total_usd), (Some(30_000), Some(30.0)));
}

#[test]
fn only_documented_tiers_share_a_rate_and_only_codex_auto_review_is_free()
{
    let mut models = Models::default();
    let (model, standard) = models.identify("codex", "gpt-6.2-astra", Some("standard"));
    assert_eq!(standard, 1.0);
    assert_eq!(models.identify("codex", "GPT-6.2-Astra", Some("priority")), (model, 2.0));
    assert_eq!(models.identify("codex", "gpt-6.2-astra", Some("ultrafast")), (model, 6.0));
    assert_eq!(models.identify("codex", "gpt-6.1-sol", Some("fast")).1, 2.5);
    assert_eq!(models.identify("codex", "gpt-6.1-sol", Some("ultrafast")).1, 8.0);
    let unspecified = models.identify("codex", "gpt-6.2-astra", None);
    assert_ne!(unspecified.0, model);
    let (other, _) = models.identify("codex", "gpt-6.2-sol", Some("standard"));
    let requests = [
        Request { model, speed_factor: 6.0, ..request(T, 100, 0.1) },
        Request { model: unspecified.0, ..request(T + 1, 100, 0.1) },
        Request { model: other, ..request(T + 2, 300, 0.3) },
    ];
    assert_eq!(models.shares(&requests, 500), [("gpt-6.2-sol".into(), 0.6), ("gpt-6.2-astra".into(), 0.4)]);
    assert_ne!(models.identify("codex", "gpt-6.2-astra", Some("flex")).0, unspecified.0);
    assert_eq!(models.identify("antigravity", "gpt-6.2-astra", Some("fast")).1, 1.0);
    assert_eq!(models.identify("codex", "codex-auto-review", None), (None, 0.0));
    assert_eq!(models.identify("codex", "code-review", None).1, 1.0);
    let end = T + 5 * HOUR;
    let rows = [reading(T, 90.0, end), reading(T + 2, 80.0, end), reading(T + 3, 75.0, end)];
    let mut data = ledger(vec![Request { speed_factor: 0.0, ..unpriced(T + 1, 10_000) },
        request(T + 2, 1000, 1.0), Request { speed_factor: 0.0, ..unpriced(T + 3, 20_000) }], T + 3);
    let f = estimate("codex", &window(300, end), data.through, &rows, &data, data.through).unwrap();
    assert_eq!((f.total_tokens, f.total_usd, f.used_tokens, f.missing_price), (Some(10_000), Some(10.0), Some(31_000), true));
    assert!(f.missing_price_models.is_empty());
    data.groups.get_mut("").unwrap().retain(|r| !r.billable());
    assert!(estimate("codex", &window(300, end), data.through, &rows, &data, data.through).unwrap().total_tokens.is_none());
}

#[test]
fn speed_scales_once_and_validation_rejects_noisy_model_rates()
{
    let history = Calibration::default();
    let work = |model, tokens, speed_factor| Workload::from_requests([Request {
        model: Some(model), speed_factor, ..request(T, tokens, 0.1)
    }].iter());
    let mut current = Calibration::default();
    for _ in 0..2
    {
        current.observe(&work(0, 100, 1.0), 5.0);
        current.observe(&work(1, 1000, 1.0), 5.0);
    }
    assert_eq!(current.predict_points(&history, &work(0, 100, 2.0)), Some(10.0));
    let mut validation = Validation::default();
    for _ in 0..3
    {
        let later = work(0, 100, 1.0);
        validation.compare(&later, 1.0, &current, &history);
        current.observe(&later, 1.0);
    }
    assert!(!validation.accepted());
}

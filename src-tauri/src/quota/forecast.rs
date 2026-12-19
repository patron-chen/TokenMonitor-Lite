mod index;
mod weights;
#[cfg(test)]
mod tests;

use std::{collections::{HashMap, HashSet}, sync::atomic::AtomicBool};

use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;

use crate::{
    pricing::Pricing, quota_history::{self, same_reset, QuotaHistory, QuotaKey, Reading, RETENTION_MS},
    settings::ToolSelection, sources::Sources,
};
use super::{QuotaWindow, ToolQuota};
use weights::{Calibration, GroupRate, Models, Request, Validation, Workload};

const MIN_POINTS: f64 = 5.0;
const MIX_WINDOW_MS: i64 = 7 * 24 * 60 * 60 * 1000;

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Weighting
{
    requests: usize,
    per_model: bool,
    shares: Vec<(String, f64)>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Forecast
{
    basis: &'static str,
    observed_at: i64,
    used_tokens: Option<u64>,
    used_usd: Option<f64>,
    missing_price: bool,
    missing_price_models: Vec<String>,
    partial: bool,
    total_tokens: Option<u64>,
    total_usd: Option<f64>,
    remaining_tokens: Option<u64>,
    remaining_usd: Option<f64>,
    weighting: Option<Weighting>,
}

#[derive(Clone, Copy, Default)]
struct Amount
{
    tokens: u64,
    usd: Option<f64>,
    missing: bool,
}

impl Amount
{
    fn add(&mut self, other: Self)
    {
        self.tokens += other.tokens;
        if let Some(cost) = other.usd { *self.usd.get_or_insert(0.0) += cost; }
        self.missing |= other.missing;
    }
}

#[derive(Default)]
struct Ledger
{
    groups: HashMap<String, Vec<Request>>,
    models: Models,
    gaps: Vec<(i64, i64)>,
    since: i64,
    through: i64,
}

fn model_group<'a>(tool: &str, model: &str, groups: &'a [String]) -> Option<&'a str>
{
    if tool == "codex" { return Some(""); }
    let model = model.to_ascii_lowercase();
    let labels: &[&str] = if model.contains("argon") { &["Gemini 4 Argon", "Gemini"] }
        else if model.contains("gemini") && model.contains("flash") { &["Gemini Flash", "Gemini"] }
        else if model.contains("gemini") { &["Gemini Pro", "Gemini"] }
        else if model.contains("claude") || model.contains("gpt") { &["Claude/GPT"] }
        else { &[] };
    labels.iter().find_map(|label| groups.iter().find(|group| group.eq_ignore_ascii_case(label)))
        .or_else(|| groups.iter().find(|group| !model.is_empty() && group.eq_ignore_ascii_case(&model)))
        .map(String::as_str)
        .or_else(|| labels.last().copied())
}

// Use the first confirmed observation of the new identity after a known account/plan change.
fn scope_start(db: &Connection, tool: &str, cutoff: i64) -> rusqlite::Result<i64>
{
    let mut since = cutoff;
    for field in ["plan", "account"]
    {
        let sql = format!("WITH identified AS (SELECT at,{field} AS value FROM quota_profiles
            WHERE tool=?1 AND {field} IS NOT NULL), latest AS (SELECT value FROM identified ORDER BY at DESC LIMIT 1)
            SELECT MIN(at) FROM identified WHERE value=(SELECT value FROM latest)
            AND at>(SELECT MAX(at) FROM identified WHERE value<>(SELECT value FROM latest))");
        let boundary: Option<i64> = db.query_row(&sql, [tool], |row| row.get(0))?;
        since = since.max(boundary.unwrap_or(cutoff));
    }
    Ok(since)
}

impl Ledger
{
    fn load(db: &Connection, provider: &ToolQuota, now: i64) -> rusqlite::Result<Option<Self>>
    {
        let tool = provider.tool;
        let Some(through) = db.query_row("SELECT at FROM forecast_scans WHERE tool=?1", [tool], |r| r.get(0)).optional()?
            else { return Ok(None) };
        let since = scope_start(db, tool, now - RETENTION_MS)?;
        let mut ledger = Self { since, through, ..Self::default() };
        let groups: Vec<_> = provider.windows.iter().map(|window| window.group.clone()).collect();
        let mut seen = HashSet::new();
        let mut query = db.prepare("SELECT r.event,r.at,r.model,r.tokens,r.usd,r.missing,t.tier FROM forecast_requests r
            LEFT JOIN forecast_request_tiers t USING(tool,path,event)
            WHERE r.tool=?1 AND r.at BETWEEN ?2 AND ?3 ORDER BY r.at,t.tier IS NULL,r.path,r.event")?;
        let mut rows = query.query(params![tool, since, through])?;
        while let Some(row) = rows.next()?
        {
            if !seen.insert(row.get::<_, String>(0)?) { continue; }
            let at = row.get(1)?;
            let model: String = row.get(2)?;
            if let Some(group) = model_group(tool, &model, &groups)
            {
                let tier: Option<String> = row.get(6)?;
                let (model, speed_factor) = ledger.models.identify(tool, &model, tier.as_deref());
                let amount = Amount { tokens: row.get(3)?, usd: row.get(4)?, missing: row.get(5)? };
                ledger.groups.entry(group.to_owned()).or_default().push(Request { at, amount, model, speed_factor });
            }
            else { ledger.gaps.push((at, at)); }
        }
        let mut gaps = db.prepare("SELECT gap_start,gap_end FROM forecast_files WHERE tool=?1 AND gap_end>=?2")?;
        for gap in gaps.query_map(params![tool, since], |row| Ok((row.get(0)?, row.get(1)?)))?
        {
            ledger.gaps.push(gap?);
        }
        ledger.gaps.sort_unstable();
        // Coalesce overlapping gaps so range lookups stay cheap on partially readable sources.
        let mut merged: Vec<(i64, i64)> = Vec::new();
        for (start, end) in ledger.gaps
        {
            if let Some(last) = merged.last_mut().filter(|last| last.1 >= start) { last.1 = last.1.max(end); }
            else { merged.push((start, end)); }
        }
        ledger.gaps = merged;
        Ok(Some(ledger))
    }

    fn events(&self, group: &str, start: i64, end: i64) -> &[Request]
    {
        let Some(events) = self.groups.get(group) else { return &[] };
        if start > end { return &[]; }
        let first = events.partition_point(|event| event.at < start);
        let last = events.partition_point(|event| event.at <= end);
        &events[first..last]
    }

    fn has_gap(&self, start: i64, end: i64) -> bool
    {
        let first_gap = self.gaps.partition_point(|(_, right)| *right < start);
        start <= end && self.gaps.get(first_gap).is_some_and(|(left, _)| *left <= end)
    }
}

struct CalibrationSample
{
    first: i64,
    baseline: f64,
    last: Reading,
}

impl CalibrationSample
{
    fn drop(&self) -> f64 { self.baseline - self.last.value }
}

#[derive(Default)]
struct CalibrationSamples
{
    samples: Vec<CalibrationSample>,
    segment_start: usize,
    rebound: Option<CalibrationSample>,
}

impl CalibrationSamples
{
    fn finish_rebound(&mut self)
    {
        if let Some(sample) = self.rebound.take().filter(|sample| sample.drop() > 0.0)
        {
            self.samples.push(sample);
        }
    }

    fn split(&mut self)
    {
        self.finish_rebound();
        self.segment_start = self.samples.len();
    }

    fn rise_to(&mut self, point: Reading)
    {
        if self.rebound.is_none() && self.samples.len() > self.segment_start
        {
            self.rebound = self.samples.pop();
        }
        let Some(sample) = &mut self.rebound else { return };
        // Reopen the previous drop so its recovered points and the intervening requests count once.
        while sample.baseline < point.value && self.samples.len() > self.segment_start
        {
            *sample = self.samples.pop().expect("sample after calibration boundary");
        }
        sample.last = point;
    }

    fn fall(&mut self, sample: CalibrationSample)
    {
        if let Some(rebound) = &mut self.rebound
        {
            rebound.last = sample.last;
            if rebound.drop() > 0.0 { self.finish_rebound(); }
        }
        else { self.samples.push(sample); }
    }
}

fn calibration_samples(
    readings: impl Iterator<Item = Reading>, ledger: &Ledger, group: &str, duration: i64,
    cycle_start: i64, merge_rebounds: bool,
) -> Vec<CalibrationSample>
{
    let mut samples = CalibrationSamples::default();
    let mut anchor = None;
    for point in readings
    {
        let Some(reset) = point.reset_at.filter(|reset| point.at < *reset && point.at >= reset - duration) else
        {
            anchor = None;
            samples.split();
            continue;
        };
        let Some((prior, prior_reset)): Option<(Reading, i64)> = anchor.replace((point, reset)) else { continue };
        let same_window = same_reset(prior_reset, reset);
        if !same_window || (prior.at < cycle_start && point.at >= cycle_start) { samples.split(); }
        let first = if same_window
        {
            if point.value == prior.value
            {
                // Keep usage accumulated while a rounded percentage is on a plateau.
                anchor = Some((prior, prior_reset));
                continue;
            }
            prior.at + 1
        }
        else if prior.value == 100.0 && point.value < 100.0 &&
            same_reset(prior_reset - duration, prior.at) && reset - duration <= prior_reset
        {
            // At full quota Antigravity advances resetAt on each poll until the first spend.
            (prior.at + 1).max(reset - duration)
        }
        else { continue };
        let drop = prior.value - point.value;
        if first > point.at || ledger.has_gap(first, point.at) || point.value == 100.0
        {
            samples.split();
            continue;
        }
        if drop > 0.0
        {
            if merge_rebounds && !ledger.events(group, first, point.at).iter().any(Request::billable)
            {
                // An unmatched drop cannot be attributed to the neighboring local requests.
                samples.split();
                continue;
            }
            samples.fall(CalibrationSample { first, baseline: prior.value, last: point });
        }
        else if merge_rebounds { samples.rise_to(point); }
    }
    samples.finish_rebound();
    samples.samples
}

fn estimate(tool: &str, window: &QuotaWindow, observed: i64, readings: &[Reading], ledger: &Ledger, now: i64) -> Option<Forecast>
{
    let minutes = window.minutes.filter(|n| matches!(n, 300 | 10_080))?;
    let duration = minutes as i64 * 60_000;
    let end = window.resets_at?;
    let mut start = end.checked_sub(duration)?;
    if now >= end || observed < start || observed >= end || observed < ledger.since { return None; }
    // A full refill can reuse the same reset timestamp. Its usage starts with the refill.
    for pair in readings.windows(2)
    {
        if pair[1].at <= observed && pair[1].at >= start && pair[1].value == 100.0 && pair[0].value < 100.0 &&
            [pair[0], pair[1]].iter().all(|p| p.reset_at.is_some_and(|reset| same_reset(reset, end)))
        {
            start = pair[1].at;
        }
    }
    let mut current = Calibration::default();
    let mut historical = Calibration::default();
    let mut validation = Validation::default();
    let mut week_rate = GroupRate::default();
    let mut missing_models = HashSet::new();
    // A manual reset starts a new calibration at the next observed reading, even across cycles.
    // Cycle usage still includes all locally recorded requests since the actual quota reset.
    let calibration_start = window.forecast_reset_at.unwrap_or(ledger.since).max(ledger.since);
    let mut readings = readings.iter().copied()
        .filter(|p| p.at >= calibration_start && p.at <= ledger.through && p.at <= observed).peekable();
    // The first reading is the baseline. Earlier usage stays in the local subtotal, outside the mix.
    let first_request = readings.peek().map_or(calibration_start, |p| p.at + 1);
    let week_start = (now - MIX_WINDOW_MS).max(first_request);
    for sample in calibration_samples(readings, ledger, &window.group, duration, start, tool == "antigravity")
    {
        let drop = sample.drop();
        let requests = ledger.events(&window.group, sample.first, sample.last.at);
        let work = Workload::from_requests(requests.iter());
        if work.calls == 0 { continue; }
        if sample.last.reset_at.is_some_and(|reset| same_reset(reset, end)) && sample.first >= start
        {
            validation.compare(&work, drop, &current, &historical);
            current.observe(&work, drop);
        }
        else if sample.last.at < start
        {
            validation.compare(&work, drop, &historical, &Calibration::default());
            historical.observe(&work, drop);
            if work.amount.missing
            {
                missing_models.extend(requests.iter().filter(|r| r.billable() && !r.priced()).map(|r| r.model));
            }
        }
        else { continue; }
        // A drop straddling the cutoff cannot be divided reliably between the two sides.
        if sample.first >= week_start { week_rate.observe(&work, drop); }
    }
    let calibration = if current.points + 1e-9 >= MIN_POINTS { Some(("current", &current)) }
        else if historical.points + 1e-9 >= MIN_POINTS { Some(("history", &historical)) } else { None };
    // Only carry historical warnings while the forecast actually uses those samples.
    if !matches!(calibration, Some(("history", _))) { missing_models.clear(); }
    let through = ledger.through.min(now);
    let cycle_start = start.max(ledger.since);
    let events = ledger.events(&window.group, cycle_start, through);
    let mut used = Amount::default();
    for event in events
    {
        used.add(event.amount);
        if event.at >= calibration_start && event.billable() && !event.priced() { missing_models.insert(event.model); }
    }
    let gap = ledger.has_gap(cycle_start, through);
    let mut result = Forecast {
        basis: "insufficient", observed_at: through, used_tokens: (through >= start).then_some(used.tokens),
        used_usd: used.usd.or_else(|| (!used.missing && through >= start).then_some(0.0)), missing_price: used.missing,
        missing_price_models: ledger.models.names(&missing_models),
        partial: gap || ledger.since > start, total_tokens: None, total_usd: None,
        remaining_tokens: None, remaining_usd: None, weighting: None,
    };
    let Some((basis, calibration)) = calibration else { return Some(result) };
    let remaining = window.remaining.clamp(0.0, 100.0);
    result.basis = basis;
    let as_of = observed.min(through);
    let week = ledger.events(&window.group, week_start, as_of);
    let mix = Workload::from_requests(week.iter());
    let mut profile = calibration.amount;
    let mut points = calibration.points;
    if mix.calls >= 3 && !ledger.has_gap(week_start, as_of)
    {
        let model_points = if validation.accepted() { current.predict_points(&historical, &mix) } else { None };
        if let Some(drop) = model_points.or_else(|| week_rate.predict_points(&mix))
        {
            profile = mix.amount;
            points = drop;
            result.weighting = Some(Weighting {
                requests: mix.calls, per_model: model_points.is_some(), shares: ledger.models.shares(week, mix.amount.tokens),
            });
            if mix.amount.missing && week_start < cycle_start
            {
                missing_models.extend(week.iter().filter(|r| r.billable() && !r.priced()).map(|r| r.model));
                result.missing_price_models = ledger.models.names(&missing_models);
            }
        }
    }

    // Keep spent quota independent of the mix. Only fill unobserved spend at the window average.
    let uncovered = (100.0 - remaining - current.points).max(0.0) / calibration.points;
    let mut recorded = Amount::default();
    for r in events.iter().take_while(|r| r.at <= as_of).filter(|r| r.billable()) { recorded.add(r.forecast_amount()); }
    let past_tokens = current.amount.tokens as f64 + uncovered * calibration.amount.tokens as f64;
    // Scaling the whole week's workload preserves each model's Token share, regardless of call count.
    let future = remaining / points;
    let future_tokens = future * profile.tokens as f64;
    result.remaining_tokens = Some(future_tokens.round() as u64);
    result.total_tokens = Some((past_tokens.max(recorded.tokens as f64) + future_tokens).round() as u64);
    // Keep the window estimate when no request in the seven-day mix has a complete price.
    result.remaining_usd = profile.usd.map(|usd| future * usd)
        .or_else(|| calibration.amount.usd.map(|usd| remaining / calibration.points * usd));
    let past_usd = current.amount.usd.unwrap_or(0.0) + uncovered * calibration.amount.usd.unwrap_or(0.0);
    result.total_usd = result.remaining_usd.map(|usd| past_usd.max(recorded.usd.unwrap_or(0.0)) + usd);
    Some(result)
}

pub(super) fn attach(history: &QuotaHistory, providers: &mut [ToolQuota], tools: ToolSelection, now: i64)
{
    let mut load = || -> rusqlite::Result<()> {
        let mut db = history.connection()?;
        db.execute_batch(index::SCHEMA)?;
        let tx = db.transaction()?;
        let mut resets = tx.prepare("SELECT at FROM forecast_resets WHERE series=?1 AND at>=?2")?;
        for provider in providers.iter_mut().filter(|p| tools.contains(p.tool) && !p.windows.is_empty())
        {
            let ledger = Ledger::load(&tx, provider, now)?;
            for window in &mut provider.windows
            {
                window.forecast = None;
                if !matches!(window.minutes, Some(300 | 10_080)) { continue; }
                let key = QuotaKey::Window { tool: provider.tool.into(), group: window.group.clone(), minutes: window.minutes };
                window.forecast_reset_at = resets.query_row(params![key.identity(), now - RETENTION_MS], |row| row.get(0)).optional()?;
                let Some(ledger) = &ledger else { continue };
                window.forecast = estimate(provider.tool, window, provider.observed_at, &quota_history::read(&tx, &key, now)?, ledger, now);
            }
        }
        Ok(())
    };
    if let Err(error) = load() { eprintln!("Could not read quota forecasts: {error}"); }
}

pub(super) fn reset(history: &QuotaHistory, key: &QuotaKey, window: &mut QuotaWindow, now: i64) -> rusqlite::Result<()>
{
    let db = history.connection()?;
    db.execute_batch(index::SCHEMA)?;
    db.execute("INSERT INTO forecast_resets (series,at) VALUES (?1,?2)
        ON CONFLICT(series) DO UPDATE SET at=excluded.at", params![key.identity(), now])?;
    window.forecast_reset_at = Some(now);
    if let Some(forecast) = &mut window.forecast
    {
        forecast.basis = "insufficient";
        forecast.total_tokens = None;
        forecast.total_usd = None;
        forecast.remaining_tokens = None;
        forecast.remaining_usd = None;
        forecast.weighting = None;
        forecast.missing_price_models.clear();
    }
    Ok(())
}

pub(super) fn observe_account(history: &QuotaHistory, sources: &Sources, now: i64)
{
    if let Some(account) = index::current_codex_account(sources)
    {
        let _ = history.connection().and_then(|db| quota_history::store_profile(&db, "codex", now, None, Some(&account)));
    }
}

pub(super) fn reprice(history: &QuotaHistory, prices: &Pricing) -> rusqlite::Result<usize>
{
    let mut db = history.connection()?;
    db.execute_batch(index::SCHEMA)?;
    let tx = db.transaction()?;
    let rows = index::reprice(&tx, prices)?;
    tx.commit()?;
    Ok(rows)
}

pub(super) fn sync(
    history: &QuotaHistory, sources: &Sources, tool: &str, now: i64, stopped: &AtomicBool, prices: &Pricing,
) -> Result<Option<ToolQuota>, Box<dyn std::error::Error>>
{
    let mut db = history.connection()?;
    db.execute_batch(index::SCHEMA)?;
    index::sync(&mut db, sources, tool, prices, now, stopped)?;
    if tool != "codex" { return Ok(None); }
    // An archived or already-indexed rollout may still be the newest quota after restart.
    let mut latest = Vec::new();
    for minutes in [300, 10_080]
    {
        let key = QuotaKey::Window { tool: tool.into(), group: String::new(), minutes: Some(minutes) };
        if let Some(reading) = quota_history::read(&db, &key, now)?.last().copied() { latest.push((minutes, reading)); }
    }
    let Some(at) = latest.iter().map(|(_, r)| r.at).max() else { return Ok(None) };
    let plan = db.query_row("SELECT plan FROM quota_profiles WHERE tool=?1 AND at<=?2 AND plan IS NOT NULL ORDER BY at DESC LIMIT 1",
        params![tool, at], |row| row.get(0)).optional()?;
    let windows = latest.into_iter().filter(|(_, r)| r.at == at).map(|(minutes, r)| QuotaWindow {
        group: String::new(), minutes: Some(minutes), remaining: r.value, resets_at: r.reset_at, forecast_reset_at: None, forecast: None,
    }).collect();
    Ok(Some(ToolQuota { tool: "codex", plan, account: None, sync_account: None, source: None,
        observed_at: at, windows, balances: vec![], banked_reset: None }))
}

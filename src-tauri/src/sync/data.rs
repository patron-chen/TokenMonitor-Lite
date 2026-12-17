use std::{collections::{BTreeMap, BTreeSet}, str::FromStr};

use chrono::{DateTime, Days, NaiveDate, Utc, Weekday};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    cache::Report,
    model::{tool_for, Activity, DailyUsage, Period, Session, SessionMetrics, Span, Summary, Usage},
    pricing::Pricing,
};

pub(crate) const SESSION_LIMIT: u32 = 200;
pub(crate) const MAX_UPLOAD: usize = 2 * 1024 * 1024;

pub(crate) fn digest(value: &str) -> String { super::config::encode(&Sha256::digest(value)) }

pub(crate) fn label(value: &str, max: usize) -> String
{
    value.trim().chars().filter(|ch| !ch.is_control()).take(max).collect()
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ModelUsage
{
    tool: String,
    model: String,
    usage: Usage,
}

pub(crate) fn models(report: &Report, prices: &Pricing) -> Vec<ModelUsage>
{
    let mut totals = BTreeMap::<_, Usage>::new();
    for entry in &report.entries
    {
        let Some(tool) = tool_for(&entry.source) else { continue };
        let model = label(&entry.model, 160);
        let model = if model.is_empty() { "unknown".into() } else { model };
        let (cost, missing) = prices.cost(entry);
        totals.entry((tool, model)).or_default().add(Usage::new(entry.counts, cost, missing));
    }
    totals.into_iter().map(|((tool, model), usage)| ModelUsage { tool: tool.into(), model, usage }).collect()
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct DailyModels
{
    pub date: NaiveDate,
    pub rows: Vec<ModelUsage>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct UsageSnapshot
{
    pub observed_at: i64,
    pub zone: String,
    pub day: NaiveDate,
    pub days: Vec<DailyModels>,
    pub total: Vec<ModelUsage>,
    pub activity: Option<Vec<DailyUsage>>,
    pub today_sessions: Sessions,
    pub month_sessions: Sessions,
}

impl UsageSnapshot
{
    pub fn clear_titles(&mut self)
    {
        for row in self.today_sessions.rows.iter_mut().chain(&mut self.month_sessions.rows)
        {
            row.title = None;
        }
    }

    fn span(&self, period: Period, now: DateTime<Utc>) -> Span
    {
        Span::new(period, now, Tz::from_str(&self.zone).unwrap_or(chrono_tz::UTC), Weekday::Mon)
    }

    fn usage(&self, period: Period, now: DateTime<Utc>) -> Box<dyn Iterator<Item = &ModelUsage> + '_>
    {
        if period == Period::AllTime { return Box::new(self.total.iter()); }
        let span = self.span(period, now);
        let today = self.span(Period::Today, now).start.expect("day range");
        Box::new(self.days.iter().filter(move |day| {
            span.start.is_none_or(|start| day.date >= start) && day.date <= span.end.unwrap_or(today)
        }).flat_map(|day| &day.rows))
    }

    pub fn summaries(&self, period: Period, now: DateTime<Utc>) -> Option<&Sessions>
    {
        let start = self.span(period, now).start?;
        match period
        {
            Period::Today if start == self.day => Some(&self.today_sessions),
            Period::Month if start <= self.day && self.day <= self.span(Period::Today, now).start? => Some(&self.month_sessions),
            _ => None,
        }
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub(crate) struct Sessions
{
    pub rows: Vec<SharedSession>,
    pub omitted: u64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SharedSession
{
    id: String,
    tool: String,
    title: Option<String>,
    models: Vec<String>,
    last_used_at: Option<i64>,
    usage: Usage,
    calls: Option<u64>,
    tokens_per_second: Option<f64>,
}

impl From<Session> for SharedSession
{
    fn from(row: Session) -> Self
    {
        let title = label(&row.title, 160);
        Self {
            id: digest(&format!("{}\0{}", row.tool, row.id)),
            tool: row.tool, title: (!title.is_empty()).then_some(title),
            models: row.models.iter().map(|model| label(model, 160)).filter(|name| !name.is_empty()).take(16).collect(),
            last_used_at: row.last_used_at, usage: row.usage,
            calls: row.metrics.calls, tokens_per_second: row.metrics.tokens_per_second,
        }
    }
}

impl SharedSession
{
    pub fn display(&self, device: &Device) -> Session
    {
        Session {
            id: self.id.clone(), tool: self.tool.clone(), title: self.title.clone().unwrap_or_default(),
            models: self.models.clone(), last_used_at: self.last_used_at, usage: self.usage,
            metrics: SessionMetrics {
                calls: self.calls, tokens_per_second: self.tokens_per_second, ..SessionMetrics::default()
            },
            device_id: Some(device.snapshot.device_id.clone()), device_name: Some(device.snapshot.name.clone()),
            sources: Vec::new(), members: Vec::new(), model_usage: Vec::new(), native_id: None, reasoning_effort: None,
            latest_model: None, archived: false, activity: None, context: None,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SharedQuota
{
    pub tool: String,
    pub account: Option<String>,
    pub plan: Option<String>,
    pub observed_at: i64,
    pub windows: Vec<SharedWindow>,
    pub balances: Vec<SharedBalance>,
    pub banked_reset: Option<SharedBank>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SharedWindow
{
    pub group: String,
    pub minutes: Option<u64>,
    pub remaining: f64,
    pub resets_at: Option<i64>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct SharedBalance
{
    pub currency: String,
    pub amount: f64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SharedBank
{
    pub available_count: u64,
    pub expirations: Vec<i64>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Snapshot
{
    pub device_id: String,
    pub name: String,
    pub interval_ms: u64,
    pub sequence: u64,
    pub usage: Option<UsageSnapshot>,
    pub quotas: Vec<SharedQuota>,
    pub title_grant: Option<String>,
}

impl Snapshot
{
    pub fn encode(&mut self) -> Result<Vec<u8>, String>
    {
        loop
        {
            let bytes = serde_json::to_vec(self).map_err(|_| "invalidSnapshot")?;
            if bytes.len() <= MAX_UPLOAD { return Ok(bytes); }
            let Some(usage) = &mut self.usage else { return Err("tooLarge".into()) };
            let rows = if usage.month_sessions.rows.len() >= usage.today_sessions.rows.len()
            {
                &mut usage.month_sessions
            }
            else { &mut usage.today_sessions };
            if rows.rows.is_empty() { return Err("tooLarge".into()); }
            // Keep totals and trim the oldest session summaries first.
            let cut = rows.rows.len().min(32);
            rows.rows.truncate(rows.rows.len() - cut);
            rows.omitted += cut as u64;
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Device
{
    pub snapshot: Snapshot,
    pub last_seen: i64,
    pub last_upload: i64,
}

impl Device
{
    pub fn online(&self, now: i64) -> bool
    {
        now.saturating_sub(self.last_seen) <= 600_000.max(self.snapshot.interval_ms as i64 * 2)
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Stats
{
    pub hub_id: String,
    pub revision: u64,
    pub now: i64,
    pub devices: Vec<Device>,
}

impl Stats
{
    pub fn clear_titles(&mut self)
    {
        for device in &mut self.devices
        {
            if let Some(usage) = &mut device.snapshot.usage { usage.clear_titles(); }
        }
    }
}

pub(crate) fn summary<'a>(snapshots: impl Iterator<Item = &'a UsageSnapshot>, period: Period, now: DateTime<Utc>) -> Option<Summary>
{
    let mut updated_at = None;
    let mut models = BTreeMap::<(&str, &str), Usage>::new();
    for snapshot in snapshots
    {
        updated_at = updated_at.max(Some(snapshot.observed_at));
        for row in snapshot.usage(period, now)
        {
            models.entry((&row.tool, &row.model)).or_default().add(row.usage);
        }
    }
    let at = updated_at?;
    Some(Summary::from_models(at, models.into_iter().map(|((tool, model), usage)| (tool.into(), model.into(), usage))))
}

pub(crate) fn activity(snapshots: &[&UsageSnapshot], now: DateTime<Utc>) -> Option<Activity>
{
    let today = snapshots.iter().filter(|row| row.activity.is_some())
        .filter_map(|row| row.span(Period::Today, now).start).max()?;
    let start = today.checked_sub_days(Days::new(230))?;
    let mut totals = BTreeMap::<NaiveDate, u64>::new();
    for row in snapshots
    {
        // Prefer the recent, complete date buckets over the graph's earlier observation.
        let recent: BTreeSet<_> = row.days.iter().map(|day| day.date).collect();
        for day in row.activity.iter().flatten()
        {
            let Ok(date) = day.date.parse::<NaiveDate>() else { continue };
            if start <= date && date < today && !recent.contains(&date)
            {
                *totals.entry(date).or_default() += day.tokens;
            }
        }
        for day in &row.days
        {
            if start <= day.date && day.date < today
            {
                let tokens = day.rows.iter().map(|row| row.usage.tokens).sum::<u64>();
                if tokens != 0 { *totals.entry(day.date).or_default() += tokens; }
            }
        }
    }
    let days = totals.into_iter().map(|(date, tokens)| DailyUsage { date: date.to_string(), tokens }).collect();
    Some(Activity { today: today.to_string(), days })
}

#[cfg(test)]
mod tests
{
    use super::*;
    use crate::model::TokenCounts;

    fn snapshot(zone: &str, date: &str, tokens: u64, cost: Option<f64>) -> UsageSnapshot
    {
        let day = date.parse().unwrap();
        let row = ModelUsage {
            tool: "codex".into(), model: "sample".into(),
            usage: Usage::new(TokenCounts { input: Some(tokens), ..TokenCounts::default() }, cost, cost.is_none()),
        };
        UsageSnapshot {
            observed_at: 1, zone: zone.into(), day, days: vec![DailyModels { date: day, rows: vec![row.clone()] }],
            total: vec![row], activity: Some(Vec::new()), today_sessions: Sessions::default(), month_sessions: Sessions::default(),
        }
    }

    #[test]
    fn expired_days_leave_today_and_remain_in_rolling_and_lifetime_totals()
    {
        let west = snapshot("America/Los_Angeles", "2026-11-30", 5, Some(0.25));
        let east = snapshot("Asia/Tokyo", "2026-11-30", 8, None);
        let now = DateTime::parse_from_rfc3339("2026-11-30T20:00:00Z").unwrap().to_utc();
        let sources = [&west, &east];
        let today = summary(sources.into_iter(), Period::Today, now).unwrap();
        assert_eq!((today.usage.tokens, today.usage.cost_usd, today.usage.missing_price), (5, Some(0.25), false));
        let total = summary(sources.into_iter(), Period::Last7, now).unwrap();
        assert_eq!((total.usage.tokens, total.usage.cost_usd, total.usage.missing_price), (13, Some(0.25), true));
        assert_eq!(summary(sources.into_iter(), Period::Month, now).unwrap().usage.tokens, 5);
        assert_eq!(summary(sources.into_iter(), Period::AllTime, now).unwrap().usage.tokens, 13);
        assert!(east.summaries(Period::Today, now).is_none());
        assert!(east.summaries(Period::Month, now).is_none());
    }

    #[test]
    fn activity_uses_recent_buckets_instead_of_counting_them_twice()
    {
        let mut current = snapshot("UTC", "2026-12-09", 10, None);
        let previous = snapshot("UTC", "2026-12-08", 8, None);
        current.days.extend(previous.days);
        current.activity = Some(vec![
            DailyUsage { date: "2026-12-08".into(), tokens: 4 },
            DailyUsage { date: "2026-11-01".into(), tokens: 30 },
        ]);
        let now = DateTime::parse_from_rfc3339("2026-12-09T20:00:00Z").unwrap().to_utc();
        let result = activity(&[&current], now).unwrap();
        assert_eq!(result.today, "2026-12-09");
        assert_eq!(result.days.iter().map(|row| row.tokens).collect::<Vec<_>>(), [30, 8]);
    }
}

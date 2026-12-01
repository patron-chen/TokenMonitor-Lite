use std::{
    sync::Mutex,
    time::Duration,
};

use chrono::{DateTime, SecondsFormat, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::app_log::AppLog;

pub(crate) const PAGE_URL: &str = "https://codex-resets.com/";
const DEFAULT_CACHE_MS: i64 = 15 * 60 * 1000;
const DEFAULT_ERROR_CACHE_MS: i64 = 30 * 1000;

#[cfg(windows)]
const FORECAST_SCRIPT: &str = concat!(
    include_str!("../../../scripts/windows-http.ps1"),
    "\n",
    include_str!("../codex_reset_forecast_windows.ps1"),
    "\nRead-CodexResetForecast"
);
// 6s HTTP timeout plus PowerShell cold-start and teardown overhead.
#[cfg(windows)]
const HELPER_TIMEOUT: Duration = Duration::from_secs(12);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ForecastStatus
{
    Scheduled,
    Active,
    Inactive,
    Unavailable,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexResetForecast
{
    pub status: ForecastStatus,
    pub chance_percent: Option<f64>,
    pub predicted_at: String,
    pub expires_at: String,
    pub observed_at: String,
    pub source_author: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scheduled_for: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scheduled_announced_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scheduled_reset_type: Option<String>,
    pub latest_reset_at: String,
    pub latest_reset_type: String,
    pub checked_at: String,
    pub page_url: &'static str,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub stale: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_kind: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_after_ms: Option<i64>,
}

#[derive(Default)]
struct CacheState
{
    cache: Option<CodexResetForecast>,
    cache_until: i64,
    last_good: Option<CodexResetForecast>,
}

pub struct CodexResetForecastCache
{
    state: Mutex<CacheState>,
    // Serialize outbound refreshes without blocking synchronous cached() reads.
    fetch_lock: Mutex<()>,
    cache_ms: i64,
    error_cache_ms: i64,
}

impl Default for CodexResetForecastCache
{
    fn default() -> Self
    {
        Self::new()
    }
}

impl CodexResetForecastCache
{
    pub fn new() -> Self
    {
        Self::with_durations(DEFAULT_CACHE_MS, DEFAULT_ERROR_CACHE_MS)
    }

    fn with_durations(cache_ms: i64, error_cache_ms: i64) -> Self
    {
        Self {
            state: Mutex::new(CacheState::default()),
            fetch_lock: Mutex::new(()),
            cache_ms,
            error_cache_ms,
        }
    }

    pub fn cached(&self) -> Option<CodexResetForecast>
    {
        self.cached_at(Utc::now().timestamp_millis())
    }

    fn cached_at(&self, now_ms: i64) -> Option<CodexResetForecast>
    {
        let guard = self.state.lock().expect("codex reset forecast cache");
        let forecast = guard.cache.as_ref()?.clone();
        let mut adjusted = forecast_at_time(forecast, now_ms);
        adjusted.retry_after_ms = Some((guard.cache_until - now_ms).max(0));
        Some(adjusted)
    }

    pub fn clear(&self)
    {
        let mut guard = self.state.lock().expect("codex reset forecast cache");
        guard.cache = None;
        guard.cache_until = 0;
        guard.last_good = None;
    }

    pub fn get(&self, force: bool, log: &AppLog) -> CodexResetForecast
    {
        self.get_with(
            force,
            || Utc::now().timestamp_millis(),
            || fetch_remote_payload(log),
            Some(log),
        )
    }

    fn get_with(
        &self,
        force: bool,
        mut now: impl FnMut() -> i64,
        fetcher: impl FnOnce() -> Result<Value, String>,
        log: Option<&AppLog>,
    ) -> CodexResetForecast
    {
        let current_time = now();
        if !force
        {
            let guard = self.state.lock().expect("codex reset forecast cache");
            if let Some(cached) = guard.cache.as_ref()
            {
                if current_time < guard.cache_until
                {
                    if let Some(log) = log
                    {
                        log.write(format_args!("codex_reset_forecast result=cache_hit status={:?}", cached.status));
                    }
                    return cached.clone();
                }
            }
        }

        let _inflight = self.fetch_lock.lock().expect("codex reset forecast fetch");
        let after_lock = now();
        if !force
        {
            let guard = self.state.lock().expect("codex reset forecast cache");
            if let Some(cached) = guard.cache.as_ref()
            {
                if after_lock < guard.cache_until
                {
                    return cached.clone();
                }
            }
        }

        if let Some(log) = log
        {
            log.write(format_args!("codex_reset_forecast fetch force={force}"));
        }
        let fetched = fetcher();
        // Evaluate validity when the response settles, not when the request started.
        let settled_time = now();
        let checked_at = format_iso_ms(settled_time);

        match fetched
        {
            Ok(payload) =>
            {
                let normalized = normalize_payload(&payload, &checked_at, settled_time);
                if normalized.status == ForecastStatus::Unavailable
                {
                    return self.store_failure(
                        settled_time,
                        checked_at,
                        "Unrecognized forecast response".into(),
                        "invalid-response",
                        log,
                    );
                }
                let success_cache_ms = cache_duration_for_forecast(&normalized, settled_time, self.cache_ms);
                let mut result = normalized;
                result.retry_after_ms = Some(success_cache_ms);
                let mut guard = self.state.lock().expect("codex reset forecast cache");
                guard.cache = Some(result.clone());
                guard.last_good = Some(result.clone());
                guard.cache_until = settled_time + success_cache_ms;
                if let Some(log) = log
                {
                    log.write(format_args!(
                        "codex_reset_forecast result=ok status={:?} retry_after_ms={success_cache_ms}",
                        result.status
                    ));
                }
                result
            }
            Err(message) => self.store_failure(settled_time, checked_at, message, "request", log),
        }
    }

    fn store_failure(
        &self,
        failure_time: i64,
        checked_at: String,
        error: String,
        error_kind: &'static str,
        log: Option<&AppLog>,
    ) -> CodexResetForecast
    {
        let mut guard = self.state.lock().expect("codex reset forecast cache");
        let fallback = guard.last_good.clone().map(|item| forecast_at_time(item, failure_time));
        let retry_after_ms = fallback
            .as_ref()
            .map_or(self.error_cache_ms, |item| cache_duration_for_forecast(item, failure_time, self.error_cache_ms));
        let next = match fallback
        {
            Some(mut item) =>
            {
                item.stale = true;
                item.checked_at = checked_at;
                item.error = Some(error);
                item.error_kind = Some(error_kind);
                item.retry_after_ms = Some(retry_after_ms);
                item
            }
            None => CodexResetForecast {
                status: ForecastStatus::Unavailable,
                chance_percent: None,
                predicted_at: String::new(),
                expires_at: String::new(),
                observed_at: String::new(),
                source_author: String::new(),
                scheduled_for: None,
                scheduled_announced_at: None,
                scheduled_reset_type: None,
                latest_reset_at: String::new(),
                latest_reset_type: String::new(),
                checked_at,
                page_url: PAGE_URL,
                stale: false,
                error: Some(error),
                error_kind: Some(error_kind),
                retry_after_ms: Some(retry_after_ms),
            },
        };
        guard.cache = Some(next.clone());
        guard.cache_until = failure_time + retry_after_ms;
        if let Some(log) = log
        {
            log.write(format_args!(
                "codex_reset_forecast result=error kind={error_kind} stale={} retry_after_ms={retry_after_ms}",
                next.stale
            ));
        }
        next
    }
}

#[cfg(windows)]
#[derive(Deserialize)]
struct HelperReply
{
    ok: bool,
    body: Option<String>,
    error: Option<String>,
}

#[cfg(windows)]
fn fetch_remote_payload(log: &AppLog) -> Result<Value, String>
{
    let reply = super::powershell_json::<HelperReply>(
        FORECAST_SCRIPT,
        &[("TOKEN_MONITOR_LITE_VERSION", env!("CARGO_PKG_VERSION").as_ref())],
        HELPER_TIMEOUT,
        log,
    )?;
    if !reply.ok
    {
        return Err(reply.error.unwrap_or_else(|| "Request failed".into()));
    }
    let body = reply.body.ok_or_else(|| "Empty response".to_string())?;
    serde_json::from_str::<Value>(&body).map_err(|_| "Invalid JSON response".into())
}

#[cfg(not(windows))]
fn fetch_remote_payload(_log: &AppLog) -> Result<Value, String>
{
    Err("Unsupported platform".into())
}

pub(crate) fn open_page() -> Result<(), &'static str>
{
    #[cfg(windows)]
    {
        use std::ptr::null;
        use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};

        let target: Vec<_> = PAGE_URL.encode_utf16().chain([0]).collect();
        if unsafe { ShellExecuteW(std::ptr::null_mut(), null(), target.as_ptr(), null(), null(), SW_SHOWNORMAL) } as isize > 32
        {
            return Ok(());
        }
    }
    Err("Could not open codex-resets.com.")
}

fn format_iso_ms(ms: i64) -> String
{
    Utc.timestamp_millis_opt(ms)
        .single()
        .map_or_else(String::new, |dt| dt.to_rfc3339_opts(SecondsFormat::Millis, true))
}

fn parse_iso_ms(value: &str) -> Option<i64>
{
    if value.is_empty() { return None; }
    DateTime::parse_from_rfc3339(value).ok().map(|dt| dt.timestamp_millis())
}

fn forecast_at_time(mut forecast: CodexResetForecast, now_ms: i64) -> CodexResetForecast
{
    if forecast.status != ForecastStatus::Active { return forecast; }
    if parse_iso_ms(&forecast.expires_at).is_some_and(|expires| expires <= now_ms)
    {
        forecast.status = ForecastStatus::Inactive;
    }
    forecast
}

fn cache_duration_for_forecast(forecast: &CodexResetForecast, now_ms: i64, maximum_ms: i64) -> i64
{
    if forecast.status != ForecastStatus::Active { return maximum_ms; }
    let Some(expires_ms) = parse_iso_ms(&forecast.expires_at) else { return maximum_ms };
    maximum_ms.min((expires_ms - now_ms).max(0))
}

fn is_defined(value: &Value) -> bool
{
    match value
    {
        Value::Null => false,
        Value::String(text) => !text.is_empty(),
        _ => true,
    }
}

fn first_defined<'a>(values: &[Option<&'a Value>]) -> Option<&'a Value>
{
    values.iter().copied().flatten().find(|value| is_defined(value))
}

fn first_object<'a>(values: &[Option<&'a Value>]) -> Option<&'a Map<String, Value>>
{
    values.iter().copied().flatten().find_map(Value::as_object)
}

fn field<'a>(object: Option<&'a Map<String, Value>>, key: &str) -> Option<&'a Value>
{
    object.and_then(|map| map.get(key))
}

fn is_numeric_string(text: &str) -> bool
{
    let s = text.trim();
    if s.is_empty() { return false; }
    let s = s.strip_prefix(['+', '-']).unwrap_or(s);
    if s.is_empty() { return false; }
    if let Some((int_part, frac_part)) = s.split_once('.')
    {
        if frac_part.is_empty() || !frac_part.bytes().all(|b| b.is_ascii_digit()) { return false; }
        int_part.is_empty() || int_part.bytes().all(|b| b.is_ascii_digit())
    }
    else
    {
        s.bytes().all(|b| b.is_ascii_digit())
    }
}

fn finite_number(value: Option<&Value>) -> Option<f64>
{
    let value = value?;
    let number = match value
    {
        Value::Number(num) => num.as_f64()?,
        Value::String(text) if is_numeric_string(text) => text.trim().parse::<f64>().ok()?,
        _ => return None,
    };
    number.is_finite().then_some(number)
}

fn finite_percent(value: Option<&Value>) -> Option<f64>
{
    let number = finite_number(value)?;
    (0.0..=100.0).contains(&number).then_some(number)
}

fn finite_ratio_percent(value: Option<&Value>) -> Option<f64>
{
    let number = finite_number(value)?;
    (0.0..=1.0).contains(&number).then_some(number * 100.0)
}

fn optional_boolean(value: Option<&Value>) -> Option<bool>
{
    let value = value?;
    match value
    {
        Value::Bool(flag) => Some(*flag),
        Value::Number(num) =>
        {
            let number = num.as_f64()?;
            if number == 1.0 { Some(true) }
            else if number == 0.0 { Some(false) }
            else { None }
        }
        Value::String(text) => match text.trim().to_ascii_lowercase().as_str()
        {
            "true" | "active" | "open" | "yes" => Some(true),
            "false" | "inactive" | "closed" | "no" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

fn iso_date(value: Option<&Value>) -> String
{
    let Some(value) = value else { return String::new() };
    match value
    {
        Value::String(text) =>
        {
            let trimmed = text.trim();
            if trimmed.is_empty() { return String::new(); }
            DateTime::parse_from_rfc3339(trimmed)
                .ok()
                .map(|dt| dt.with_timezone(&Utc).to_rfc3339_opts(SecondsFormat::Millis, true))
                .unwrap_or_default()
        }
        Value::Number(num) =>
        {
            let Some(ms) = num.as_f64().filter(|n| n.is_finite()) else { return String::new() };
            format_iso_ms(ms.trunc() as i64)
        }
        _ => String::new(),
    }
}

fn reset_type_whitelist(value: Option<&Value>) -> String
{
    let text = value.and_then(Value::as_str).unwrap_or("").trim().to_ascii_lowercase();
    if matches!(text.as_str(), "banked" | "regular") { text } else { String::new() }
}

fn has_explicit_null_watch(map: Option<&Map<String, Value>>) -> bool
{
    let Some(map) = map else { return false };
    matches!(map.get("activeWatch"), Some(Value::Null))
        || matches!(map.get("active_watch"), Some(Value::Null))
}

pub(crate) fn normalize_payload(payload: &Value, checked_at: &str, now_ms: i64) -> CodexResetForecast
{
    let Some(root) = payload.as_object() else
    {
        return CodexResetForecast {
            status: ForecastStatus::Unavailable,
            chance_percent: None,
            predicted_at: String::new(),
            expires_at: String::new(),
            observed_at: String::new(),
            source_author: String::new(),
            scheduled_for: None,
            scheduled_announced_at: None,
            scheduled_reset_type: None,
            latest_reset_at: String::new(),
            latest_reset_type: String::new(),
            checked_at: checked_at.to_owned(),
            page_url: PAGE_URL,
            stale: false,
            error: None,
            error_kind: None,
            retry_after_ms: None,
        };
    };

    let data = first_object(&[root.get("data"), Some(payload)]);
    let scheduled_reset = first_object(&[
        field(data, "scheduledReset"),
        field(data, "scheduled_reset"),
        root.get("scheduledReset"),
        root.get("scheduled_reset"),
    ]);
    let scheduled_status = field(scheduled_reset, "status")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let has_scheduled_reset = scheduled_status == "scheduled";
    let scheduled_for = iso_date(first_defined(&[
        field(scheduled_reset, "scheduledFor"),
        field(scheduled_reset, "scheduled_for"),
    ]));
    let scheduled_announced_at = iso_date(first_defined(&[
        field(scheduled_reset, "announcedAt"),
        field(scheduled_reset, "announced_at"),
    ]));
    let scheduled_reset_type = reset_type_whitelist(first_defined(&[
        field(scheduled_reset, "resetType"),
        field(scheduled_reset, "reset_type"),
    ]));

    let explicitly_no_active_watch = has_explicit_null_watch(data) || has_explicit_null_watch(Some(root));
    let watch = first_object(&[
        field(data, "activeWatch"),
        field(data, "active_watch"),
        field(data, "watch"),
        field(data, "resetWatch"),
        field(data, "reset_watch"),
        field(data, "forecast"),
        field(data, "prediction"),
        root.get("activeWatch"),
        root.get("active_watch"),
        root.get("forecast"),
        root.get("prediction"),
    ]);
    let forecast = first_object(&[field(watch, "forecast"), field(watch, "prediction")]).or(watch);
    let watch_source = first_object(&[
        field(watch, "source"),
        field(watch, "signal"),
        field(watch, "sourcePost"),
        field(watch, "source_post"),
        field(watch, "sourceTweet"),
        field(watch, "source_tweet"),
        field(forecast, "source"),
        field(data, "source"),
    ]);
    let scheduled_source = first_object(&[field(scheduled_reset, "source")]);
    let source = if has_scheduled_reset { scheduled_source } else { watch_source };

    let explicitly_active = optional_boolean(first_defined(&[
        field(watch, "active"),
        field(watch, "isActive"),
        field(watch, "is_active"),
        field(watch, "status"),
        field(forecast, "active"),
    ]));
    let chance_percent = finite_percent(first_defined(&[
        field(forecast, "resetChancePercent"),
        field(forecast, "reset_chance_percent"),
        field(forecast, "chancePercent"),
        field(forecast, "chance_percent"),
        field(forecast, "probabilityPercent"),
        field(forecast, "probability_percent"),
        field(forecast, "percentage"),
    ]))
    .or_else(|| {
        finite_ratio_percent(first_defined(&[
            field(forecast, "probability"),
            field(forecast, "probability48h"),
            field(forecast, "probability_48h"),
            field(forecast, "chance"),
            field(forecast, "confidence"),
            field(forecast, "score"),
            field(data, "forecastProbability"),
            field(data, "forecast_probability"),
        ]))
    });
    let predicted_at = iso_date(first_defined(&[
        field(forecast, "predictedAt"),
        field(forecast, "predicted_at"),
        field(forecast, "expectedAt"),
        field(forecast, "expected_at"),
        field(forecast, "targetAt"),
        field(forecast, "target_at"),
        field(forecast, "predictedFor"),
        field(forecast, "predicted_for"),
        field(forecast, "expectedResetAt"),
        field(forecast, "expected_reset_at"),
        field(forecast, "deadline"),
        field(forecast, "until"),
        field(forecast, "by"),
    ]));
    let expires_at = iso_date(first_defined(&[
        field(forecast, "validUntil"),
        field(forecast, "valid_until"),
        field(forecast, "expiresAt"),
        field(forecast, "expires_at"),
        field(watch, "validUntil"),
        field(watch, "valid_until"),
        field(watch, "expiresAt"),
        field(watch, "expires_at"),
    ]));
    let observed_at = iso_date(first_defined(&[
        field(source, "observedAt"),
        field(source, "observed_at"),
        field(source, "createdAt"),
        field(source, "created_at"),
        field(source, "publishedAt"),
        field(source, "published_at"),
        field(source, "postedAt"),
        field(source, "posted_at"),
        field(source, "timestamp"),
        field(watch, "observedAt"),
        field(watch, "observed_at"),
        field(forecast, "observedAt"),
        field(forecast, "observed_at"),
    ]));

    let latest_reset = first_defined(&[
        field(data, "latestReset"),
        field(data, "latest_reset"),
        field(data, "latestResetAt"),
        field(data, "latest_reset_at"),
        field(data, "lastReset"),
        field(data, "last_reset"),
        field(data, "lastResetAt"),
        field(data, "last_reset_at"),
        root.get("latestReset"),
        root.get("latest_reset"),
        root.get("lastReset"),
        root.get("last_reset"),
    ]);
    let latest_reset_record = latest_reset.and_then(Value::as_object);
    let latest_reset_scalar = latest_reset.filter(|value| !value.is_object());
    let latest_reset_at = iso_date(first_defined(&[
        latest_reset_scalar,
        field(latest_reset_record, "resetAt"),
        field(latest_reset_record, "reset_at"),
        field(latest_reset_record, "occurredAt"),
        field(latest_reset_record, "occurred_at"),
        field(latest_reset_record, "announcedAt"),
        field(latest_reset_record, "announced_at"),
        field(latest_reset_record, "createdAt"),
        field(latest_reset_record, "created_at"),
        field(latest_reset_record, "timestamp"),
        field(latest_reset_record, "date"),
        field(latest_reset_record, "at"),
    ]));
    let latest_reset_type = reset_type_whitelist(first_defined(&[
        field(latest_reset_record, "resetType"),
        field(latest_reset_record, "reset_type"),
    ]));

    let source_author_raw = first_defined(&[
        field(source, "authorHandle"),
        field(source, "author_handle"),
        field(source, "author").filter(|value| value.is_string()),
        field(source, "handle"),
        field(source, "username"),
    ]);
    let source_author: String = source_author_raw
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .chars()
        .take(80)
        .collect();

    let has_prediction = chance_percent.is_some() || !predicted_at.is_empty();
    let has_strong_watch = field(watch, "level")
        .and_then(Value::as_str)
        .is_some_and(|level| level.trim().eq_ignore_ascii_case("strong"));
    let recognized = has_scheduled_reset
        || explicitly_no_active_watch
        || explicitly_active.is_some()
        || has_prediction
        || has_strong_watch;

    if !recognized
    {
        return CodexResetForecast {
            status: ForecastStatus::Unavailable,
            chance_percent: None,
            predicted_at: String::new(),
            expires_at: String::new(),
            observed_at,
            source_author,
            scheduled_for: None,
            scheduled_announced_at: None,
            scheduled_reset_type: None,
            latest_reset_at,
            latest_reset_type,
            checked_at: checked_at.to_owned(),
            page_url: PAGE_URL,
            stale: false,
            error: None,
            error_kind: None,
            retry_after_ms: None,
        };
    }

    let active = if explicitly_no_active_watch
    {
        false
    }
    else
    {
        explicitly_active.unwrap_or(has_prediction || has_strong_watch)
    };
    let status = if has_scheduled_reset
    {
        ForecastStatus::Scheduled
    }
    else if active
    {
        ForecastStatus::Active
    }
    else
    {
        ForecastStatus::Inactive
    };

    forecast_at_time(
        CodexResetForecast {
            status,
            chance_percent,
            predicted_at,
            expires_at,
            observed_at,
            source_author,
            scheduled_for: has_scheduled_reset.then_some(scheduled_for),
            scheduled_announced_at: has_scheduled_reset.then_some(scheduled_announced_at),
            scheduled_reset_type: has_scheduled_reset.then_some(scheduled_reset_type),
            latest_reset_at,
            latest_reset_type,
            checked_at: checked_at.to_owned(),
            page_url: PAGE_URL,
            stale: false,
            error: None,
            error_kind: None,
            retry_after_ms: None,
        },
        now_ms,
    )
}

#[cfg(test)]
mod tests
{
    use std::cell::Cell;
    use serde_json::json;
    use super::*;

    fn ms(iso: &str) -> i64
    {
        DateTime::parse_from_rfc3339(iso).unwrap().timestamp_millis()
    }

    fn normalize(payload: Value, checked_at: &str) -> CodexResetForecast
    {
        normalize_payload(&payload, checked_at, ms(checked_at))
    }

    #[test]
    fn normalizes_active_camel_case_reset_watch()
    {
        let result = normalize(
            json!({
                "latestReset": { "occurredAt": "2026-08-29T20:43:00Z", "resetType": "regular" },
                "activeWatch": {
                    "active": true,
                    "probability": 0.75,
                    "validUntil": "2026-08-31T07:00:00Z",
                    "observedAt": "2026-08-30T03:00:00Z",
                    "source": {
                        "author": "@thsottiaux",
                        "text": "This content must not cross into the renderer.",
                        "createdAt": "2026-08-30T02:30:00Z"
                    }
                }
            }),
            "2026-08-30T04:00:00Z",
        );

        assert_eq!(result.status, ForecastStatus::Active);
        assert_eq!(result.chance_percent, Some(75.0));
        assert_eq!(result.predicted_at, "");
        assert_eq!(result.expires_at, "2026-08-31T07:00:00.000Z");
        assert_eq!(result.observed_at, "2026-08-30T02:30:00.000Z");
        assert_eq!(result.source_author, "@thsottiaux");
        assert_eq!(result.latest_reset_at, "2026-08-29T20:43:00.000Z");
        assert_eq!(result.latest_reset_type, "regular");
        assert_eq!(result.page_url, PAGE_URL);
        let serialized = serde_json::to_value(&result).unwrap();
        assert!(serialized.get("sourceText").is_none());
        assert!(serialized.get("text").is_none());
    }

    #[test]
    fn normalizes_public_v1_status_and_strong_watch_without_chance()
    {
        let payload = json!({
            "data": {
                "latest_reset": { "announced_at": "2026-09-26T18:17:54.000Z", "reset_type": "banked" },
                "scheduled_reset": null,
                "active_watch": {
                    "level": "strong",
                    "reset_chance_percent": null,
                    "forecast_window": "around DevDay",
                    "observed_at": "2026-09-27T10:39:35.426Z",
                    "expires_at": "2026-09-30T06:59:59.999Z",
                    "source": { "author": "thsottiaux" }
                }
            }
        });
        let active = normalize(payload.clone(), "2026-09-28T03:35:48.181Z");
        assert_eq!(active.status, ForecastStatus::Active);
        assert_eq!(active.chance_percent, None);
        assert_eq!(active.latest_reset_type, "banked");
        assert_eq!(active.source_author, "thsottiaux");

        let expired = normalize(payload, "2026-09-30T06:59:59.999Z");
        assert_eq!(expired.status, ForecastStatus::Inactive);
    }

    #[test]
    fn prefers_scheduled_reset_over_empty_active_watch_and_drops_unknown_types()
    {
        let payload = json!({
            "data": {
                "latest_reset": { "announced_at": "2026-09-08T01:56:57.501Z", "reset_type": "surprise<script>" },
                "scheduled_reset": {
                    "status": "scheduled",
                    "reset_type": "regular",
                    "announced_at": "2026-09-12T03:20:36.000Z",
                    "scheduled_for": "2026-09-12T07:00:00.000Z",
                    "text": "Should not leak",
                    "source": { "author": "thsottiaux", "url": "https://x.com/example" }
                },
                "active_watch": null
            }
        });
        let result = normalize(payload, "2026-09-12T05:15:02.280Z");
        assert_eq!(result.status, ForecastStatus::Scheduled);
        assert_eq!(result.scheduled_for.as_deref(), Some("2026-09-12T07:00:00.000Z"));
        assert_eq!(result.scheduled_announced_at.as_deref(), Some("2026-09-12T03:20:36.000Z"));
        assert_eq!(result.scheduled_reset_type.as_deref(), Some("regular"));
        assert_eq!(result.source_author, "thsottiaux");
        assert_eq!(result.latest_reset_type, "");
    }

    #[test]
    fn distinguishes_percent_from_ratio_and_fails_closed_on_unknown_schema()
    {
        assert_eq!(normalize(json!({"forecast": {"reset_chance_percent": 1}}), "2026-08-30T04:00:00Z").chance_percent, Some(1.0));
        assert_eq!(normalize(json!({"forecast": {"reset_chance_percent": 0.5}}), "2026-08-30T04:00:00Z").chance_percent, Some(0.5));
        assert_eq!(normalize(json!({"forecast": {"probability": "0.89"}}), "2026-08-30T04:00:00Z").chance_percent, Some(89.0));
        assert_eq!(normalize(json!({"forecast": {"reset_chance_percent": 120}}), "2026-08-30T04:00:00Z").status, ForecastStatus::Unavailable);
        assert_eq!(normalize(json!({"forecast": {"probability": 1.2}}), "2026-08-30T04:00:00Z").status, ForecastStatus::Unavailable);
        assert_eq!(normalize(json!({"ok": true}), "2026-08-30T04:00:00Z").status, ForecastStatus::Unavailable);
        assert_eq!(normalize(json!({"forecast": {"probability": " "}}), "2026-08-30T04:00:00Z").status, ForecastStatus::Unavailable);
        assert_eq!(normalize(json!({"data": {"active_watch": null}}), "2026-08-30T04:00:00Z").status, ForecastStatus::Inactive);
    }

    #[test]
    fn cache_honors_expiry_window_and_preserves_stale_without_keeping_expired_active()
    {
        let cache = CodexResetForecastCache::with_durations(DEFAULT_CACHE_MS, DEFAULT_ERROR_CACHE_MS);
        let now = Cell::new(ms("2026-08-30T04:00:00Z"));
        let calls = Cell::new(0);

        let first = cache.get_with(
            false,
            || now.get(),
            || {
                calls.set(calls.get() + 1);
                Ok(json!({
                    "data": {
                        "active_watch": {
                            "active": true,
                            "reset_chance_percent": 75,
                            "observed_at": "2026-08-30T03:00:00Z",
                            "expires_at": "2026-08-30T04:00:01Z"
                        }
                    }
                }))
            },
            None,
        );
        assert_eq!(first.status, ForecastStatus::Active);
        assert_eq!(first.retry_after_ms, Some(1000));
        assert_eq!(calls.get(), 1);

        // Cache hit before expiry.
        now.set(now.get() + 500);
        let cached = cache.get_with(false, || now.get(), || panic!("should hit cache"), None);
        assert_eq!(cached.status, ForecastStatus::Active);

        // Force failure preserves active while not yet expired.
        let stale_before = cache.get_with(true, || now.get(), || Err("offline".into()), None);
        assert_eq!(stale_before.status, ForecastStatus::Active);
        assert!(stale_before.stale);
        assert_eq!(stale_before.error_kind, Some("request"));
        assert_eq!(stale_before.retry_after_ms, Some(500));

        // At expiry boundary, cached fallback degrades to inactive and uses full error cache window.
        now.set(now.get() + 500);
        let stale_at_expiry = cache.get_with(false, || now.get(), || Err("offline".into()), None);
        assert_eq!(stale_at_expiry.status, ForecastStatus::Inactive);
        assert!(stale_at_expiry.stale);
        assert_eq!(stale_at_expiry.retry_after_ms, Some(DEFAULT_ERROR_CACHE_MS));

        cache.clear();
        assert!(cache.cached_at(now.get()).is_none());
    }

    #[test]
    fn unrecognized_response_becomes_invalid_response_and_preserves_last_good()
    {
        let cache = CodexResetForecastCache::with_durations(1000, 100);
        let now = Cell::new(ms("2026-08-30T04:00:00Z"));

        let first = cache.get_with(
            false,
            || now.get(),
            || Ok(json!({ "forecast": { "reset_chance_percent": 75 } })),
            None,
        );
        assert_eq!(first.status, ForecastStatus::Active);

        now.set(now.get() + 1001);
        let invalid = cache.get_with(false, || now.get(), || Ok(json!({ "ok": true })), None);
        assert_eq!(invalid.status, ForecastStatus::Active);
        assert_eq!(invalid.chance_percent, Some(75.0));
        assert!(invalid.stale);
        assert_eq!(invalid.error_kind, Some("invalid-response"));
        assert_eq!(invalid.retry_after_ms, Some(100));
    }
}

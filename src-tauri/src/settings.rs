use std::{fs, path::{Path, PathBuf}, sync::Mutex, time::Duration};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct ToolSelection
{
    pub codex: bool,
    pub antigravity: bool,
    pub dsh: bool,
}

impl Default for ToolSelection
{
    fn default() -> Self { Self { codex: true, antigravity: true, dsh: true } }
}

impl ToolSelection
{
    pub const IDS: [&'static str; 3] = ["codex", "antigravity", "dsh"];

    pub fn contains(self, id: &str) -> bool
    {
        match id
        {
            "codex" => self.codex,
            "antigravity" => self.antigravity,
            "dsh" => self.dsh,
            _ => false,
        }
    }

    pub fn enabled(self) -> impl Iterator<Item = &'static str>
    {
        Self::IDS.into_iter().filter(move |id| self.contains(id))
    }

    pub fn any(self) -> bool { self.codex || self.antigravity || self.dsh }

    pub fn scope(self, key: String) -> String
    {
        // Existing all-tool snapshots keep their original range key.
        if self == Self::default() { key }
        else { format!("{key}|tools:{}", self.enabled().collect::<Vec<_>>().join(",")) }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub enum Cadence
{
    #[default]
    #[serde(rename = "live")]
    TwentyMinutes,
    #[serde(rename = "5m")]
    FiveMinutes,
    #[serde(rename = "15m")]
    FifteenMinutes,
    #[serde(rename = "30m")]
    ThirtyMinutes,
}

impl Cadence
{
    pub fn tray_limit(self) -> Duration
    {
        let minutes = match self
        {
            // Keep the original "live" setting readable by existing installations.
            Self::TwentyMinutes => 20,
            Self::FiveMinutes => 5,
            Self::FifteenMinutes => 15,
            Self::ThirtyMinutes => 30,
        };
        Duration::from_secs(minutes * 60)
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct CollectionSettings
{
    pub cadence: Cadence,
    pub tools: ToolSelection,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct QuotaSettings
{
    pub tools: ToolSelection,
    pub refresh_minutes: u8,
    pub codex_reset_forecast: bool,
}

impl Default for QuotaSettings
{
    fn default() -> Self
    {
        Self { tools: ToolSelection::default(), refresh_minutes: 2, codex_reset_forecast: false }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum StatisticsRange
{
    Week,
    Last7,
    #[default]
    Last30,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Language
{
    #[default]
    System,
    #[serde(rename = "en")]
    English,
    #[serde(rename = "zh-CN")]
    Chinese,
}

impl Language
{
    pub fn resolve(self) -> Self
    {
        if self != Self::System { return self; }
        #[cfg(windows)]
        {
            use windows_sys::Win32::Globalization::GetUserDefaultUILanguage;
            const LANG_CHINESE: u16 = 4;
            // The low ten bits identify the language across regional variants.
            if unsafe { GetUserDefaultUILanguage() } & 0x3ff == LANG_CHINESE
            {
                return Self::Chinese;
            }
        }
        Self::English
    }
}

pub const MIN_HOME_ITEM_COUNT: u8 = 1;
pub const MAX_HOME_ITEM_COUNT: u8 = 20;
pub const DEFAULT_HOME_TOOL_COUNT: u8 = 5;
pub const DEFAULT_HOME_MODEL_COUNT: u8 = 4;
pub const DEFAULT_HOME_SESSION_COUNT: u8 = 5;
pub const DEFAULT_HOME_DEVICE_COUNT: u8 = 4;

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum HomeModuleId
{
    Limits,
    Tools,
    Models,
    Activity,
    Sessions,
    Devices,
}

impl HomeModuleId
{
    pub const ALL: [Self; 6] = [
        Self::Limits, Self::Tools, Self::Models, Self::Activity, Self::Sessions, Self::Devices,
    ];
    pub const DEFAULT_HIDDEN: [Self; 2] = [Self::Tools, Self::Devices];
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ToolId
{
    Codex,
    Antigravity,
    Dsh,
}

impl ToolId
{
    pub const ALL: [Self; 3] = [Self::Codex, Self::Antigravity, Self::Dsh];
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct HomeModuleCounts
{
    pub tools: u8,
    pub models: u8,
    pub sessions: u8,
    pub devices: u8,
}

impl Default for HomeModuleCounts
{
    fn default() -> Self
    {
        Self {
            tools: DEFAULT_HOME_TOOL_COUNT,
            models: DEFAULT_HOME_MODEL_COUNT,
            sessions: DEFAULT_HOME_SESSION_COUNT,
            devices: DEFAULT_HOME_DEVICE_COUNT,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct HomeActivitySettings
{
    pub heatmap: bool,
    pub trend: bool,
}

impl Default for HomeActivitySettings
{
    fn default() -> Self { Self { heatmap: true, trend: true } }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct HomeLimitsSettings
{
    pub order: Vec<ToolId>,
    pub hidden: Vec<ToolId>,
}

impl Default for HomeLimitsSettings
{
    fn default() -> Self { Self { order: ToolId::ALL.to_vec(), hidden: Vec::new() } }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct HomeSettings
{
    pub order: Vec<HomeModuleId>,
    pub hidden: Vec<HomeModuleId>,
    pub counts: HomeModuleCounts,
    pub limits: HomeLimitsSettings,
    pub activity: HomeActivitySettings,
}

impl Default for HomeSettings
{
    fn default() -> Self
    {
        Self {
            order: HomeModuleId::ALL.to_vec(),
            hidden: HomeModuleId::DEFAULT_HIDDEN.to_vec(),
            counts: HomeModuleCounts::default(),
            limits: HomeLimitsSettings::default(),
            activity: HomeActivitySettings::default(),
        }
    }
}

fn normalize_order<T: Copy + Eq>(values: &[T], defaults: &[T]) -> Vec<T>
{
    let mut normalized = Vec::with_capacity(defaults.len());
    for &item in values
    {
        if !normalized.contains(&item) { normalized.push(item); }
    }
    for &item in defaults
    {
        if !normalized.contains(&item) { normalized.push(item); }
    }
    normalized
}

fn dedupe<T: Copy + Eq>(values: &[T]) -> Vec<T>
{
    let mut unique = Vec::with_capacity(values.len());
    for &item in values
    {
        if !unique.contains(&item) { unique.push(item); }
    }
    unique
}

fn fallback_count(value: u8, default: u8) -> u8
{
    if (MIN_HOME_ITEM_COUNT..=MAX_HOME_ITEM_COUNT).contains(&value) { value } else { default }
}

impl HomeSettings
{
    pub fn normalize(&mut self)
    {
        self.order = normalize_order(&self.order, &HomeModuleId::ALL);
        self.hidden = dedupe(&self.hidden);
        if self.hidden.len() >= HomeModuleId::ALL.len()
        {
            self.hidden = HomeModuleId::DEFAULT_HIDDEN.to_vec();
        }
        self.counts.tools = fallback_count(self.counts.tools, DEFAULT_HOME_TOOL_COUNT);
        self.counts.models = fallback_count(self.counts.models, DEFAULT_HOME_MODEL_COUNT);
        self.counts.sessions = fallback_count(self.counts.sessions, DEFAULT_HOME_SESSION_COUNT);
        self.counts.devices = fallback_count(self.counts.devices, DEFAULT_HOME_DEVICE_COUNT);
        self.limits.order = normalize_order(&self.limits.order, &ToolId::ALL);
        self.limits.hidden = dedupe(&self.limits.hidden);
        if !self.activity.heatmap && !self.activity.trend
        {
            self.activity = HomeActivitySettings::default();
        }
    }

    pub fn validate(&self) -> Result<(), String>
    {
        for count in [self.counts.tools, self.counts.models, self.counts.sessions, self.counts.devices]
        {
            if !(MIN_HOME_ITEM_COUNT..=MAX_HOME_ITEM_COUNT).contains(&count)
            {
                return Err("Invalid home item count.".into());
            }
        }
        if !self.activity.heatmap && !self.activity.trend
        {
            return Err("At least one activity chart must remain visible.".into());
        }
        if dedupe(&self.hidden).len() >= HomeModuleId::ALL.len()
        {
            return Err("At least one home module must remain visible.".into());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Preferences
{
    pub language: Language,
    pub statistics_range: StatisticsRange,
    pub home: HomeSettings,
    pub collection: CollectionSettings,
    pub quotas: QuotaSettings,
    pub auto_update: bool,
}

impl Default for Preferences
{
    fn default() -> Self
    {
        Self {
            language: Language::default(), statistics_range: StatisticsRange::default(),
            home: HomeSettings::default(),
            collection: CollectionSettings::default(), quotas: QuotaSettings::default(), auto_update: true,
        }
    }
}

impl Preferences
{
    pub fn home_session_preview_limit(&self) -> u8
    {
        if self.home.hidden.contains(&HomeModuleId::Sessions) { 0 }
        else { self.home.counts.sessions }
    }
}

fn decode_preferences(bytes: &[u8]) -> Preferences
{
    let Ok(raw) = serde_json::from_slice::<serde_json::Value>(bytes) else { return Preferences::default(); };
    let has_home = raw.as_object().is_some_and(|object| object.contains_key("home"));
    let mut value: Preferences = serde_json::from_value(raw.clone()).unwrap_or_default();
    // Migrate legacy single-field `homeSessionCount` when `home` has not been persisted yet.
    if !has_home
    {
        if let Some(count) = raw.get("homeSessionCount").and_then(serde_json::Value::as_u64)
        {
            if count == 0
            {
                if !value.home.hidden.contains(&HomeModuleId::Sessions)
                {
                    value.home.hidden.push(HomeModuleId::Sessions);
                }
            }
            else if (u64::from(MIN_HOME_ITEM_COUNT)..=u64::from(MAX_HOME_ITEM_COUNT)).contains(&count)
            {
                value.home.counts.sessions = count as u8;
            }
        }
    }
    if ![1, 2, 5, 15, 30].contains(&value.quotas.refresh_minutes)
    {
        value.quotas.refresh_minutes = QuotaSettings::default().refresh_minutes;
    }
    value.home.normalize();
    value
}

pub struct PreferencesStore
{
    file: PathBuf,
    value: Mutex<Preferences>,
}

impl PreferencesStore
{
    pub fn load(root: &Path) -> Self
    {
        let file = root.join("settings.json");
        let value = fs::read(&file).map(|bytes| decode_preferences(&bytes)).unwrap_or_default();
        Self { file, value: Mutex::new(value) }
    }

    pub fn get(&self) -> Preferences
    {
        self.value.lock().expect("runtime settings").clone()
    }

    pub fn save(&self, mut next: Preferences) -> Result<Preferences, String>
    {
        if ![1, 2, 5, 15, 30].contains(&next.quotas.refresh_minutes)
        {
            return Err("Invalid quota refresh frequency.".into());
        }
        next.home.validate()?;
        next.home.normalize();
        let mut value = self.value.lock().expect("runtime settings");
        let previous = value.clone();
        if previous != next
        {
            let encoded = serde_json::to_vec(&next).map_err(|error| error.to_string())?;
            let temporary = self.file.with_extension("tmp");
            fs::write(&temporary, encoded).and_then(|_| fs::rename(&temporary, &self.file))
                .map_err(|_| "Could not save the local settings.".to_string())?;
            *value = next;
        }
        Ok(previous)
    }
}

#[cfg(test)]
mod tests
{
    use super::*;

    #[test]
    fn existing_settings_default_to_live_collection_and_all_tools()
    {
        let settings: Preferences = serde_json::from_str(r#"{"quotas":{"tools":{"codex":false}}}"#).unwrap();
        assert_eq!(settings.language, Language::System);
        assert_eq!(settings.statistics_range, StatisticsRange::Last30);
        assert_eq!(settings.collection, CollectionSettings::default());
        assert_eq!(settings.quotas.refresh_minutes, 2);
        assert!(!settings.quotas.codex_reset_forecast);
        assert_eq!(settings.quotas.tools.enabled().collect::<Vec<_>>(), ["antigravity", "dsh"]);
        assert_eq!(settings.collection.tools.scope("today".into()), "today");
        assert_eq!(settings.quotas.tools.scope("today".into()), "today|tools:antigravity,dsh");
    }

    #[test]
    fn codex_reset_forecast_defaults_off_and_round_trips()
    {
        assert!(!Preferences::default().quotas.codex_reset_forecast);
        let enabled: Preferences = serde_json::from_str(r#"{"quotas":{"codexResetForecast":true}}"#).unwrap();
        assert!(enabled.quotas.codex_reset_forecast);
        assert_eq!(serde_json::to_value(enabled).unwrap()["quotas"]["codexResetForecast"], true);
    }

    #[test]
    fn automatic_updates_default_on_and_can_stay_disabled()
    {
        assert!(Preferences::default().auto_update);
        assert!(serde_json::from_str::<Preferences>(r#"{"language":"en"}"#).unwrap().auto_update);
        let disabled: Preferences = serde_json::from_str(r#"{"autoUpdate":false}"#).unwrap();
        assert!(!disabled.auto_update);
        assert_eq!(serde_json::to_value(disabled).unwrap()["autoUpdate"], false);
    }

    #[test]
    fn language_round_trips_with_the_frontend_option_values()
    {
        for (language, option) in [
            (Language::System, "system"), (Language::English, "en"), (Language::Chinese, "zh-CN"),
        ]
        {
            let settings = Preferences { language, ..Preferences::default() };
            let serialized = serde_json::to_value(&settings).unwrap();
            assert_eq!(serialized["language"], option);
            assert_eq!(serde_json::from_value::<Preferences>(serialized).unwrap(), settings);
        }
        assert_eq!(Language::English.resolve(), Language::English);
        assert_eq!(Language::Chinese.resolve(), Language::Chinese);
    }

    #[test]
    fn statistics_range_matches_the_period_keys_in_saved_settings()
    {
        for (range, key) in [
            (StatisticsRange::Week, "week"), (StatisticsRange::Last7, "last7"), (StatisticsRange::Last30, "last30"),
        ]
        {
            let settings = Preferences { statistics_range: range, ..Preferences::default() };
            let serialized = serde_json::to_value(&settings).unwrap();
            assert_eq!(serialized["statisticsRange"], key);
            assert_eq!(serde_json::from_value::<Preferences>(serialized).unwrap(), settings);
        }
    }

    #[test]
    fn home_settings_default_migrate_normalize_and_validate()
    {
        let defaults = Preferences::default();
        assert_eq!(defaults.home.order, HomeModuleId::ALL);
        assert_eq!(defaults.home.hidden, HomeModuleId::DEFAULT_HIDDEN);
        assert_eq!(defaults.home_session_preview_limit(), DEFAULT_HOME_SESSION_COUNT);
        let serialized = serde_json::to_value(&defaults).unwrap();
        assert_eq!(serialized["home"]["order"], serde_json::json!(["limits", "tools", "models", "activity", "sessions", "devices"]));
        assert_eq!(serialized["home"]["hidden"], serde_json::json!(["tools", "devices"]));
        assert_eq!(serialized["home"]["counts"], serde_json::json!({ "tools": 5, "models": 4, "sessions": 5, "devices": 4 }));
        assert_eq!(serde_json::from_value::<Preferences>(serialized).unwrap(), defaults);

        let dir = std::env::temp_dir().join(format!("token-monitor-lite-settings-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("settings.json");

        // Legacy homeSessionCount = 0 hides sessions and retains default session count.
        fs::write(&file, r#"{"homeSessionCount":0}"#).unwrap();
        let hidden_store = PreferencesStore::load(&dir);
        let hidden_prefs = hidden_store.get();
        assert!(hidden_prefs.home.hidden.contains(&HomeModuleId::Sessions));
        assert_eq!(hidden_prefs.home.counts.sessions, DEFAULT_HOME_SESSION_COUNT);
        assert_eq!(hidden_prefs.home_session_preview_limit(), 0);

        // Legacy homeSessionCount = 12 migrates to home.counts.sessions.
        fs::write(&file, r#"{"homeSessionCount":12}"#).unwrap();
        let count_prefs = PreferencesStore::load(&dir).get();
        assert!(!count_prefs.home.hidden.contains(&HomeModuleId::Sessions));
        assert_eq!(count_prefs.home.counts.sessions, 12);
        assert_eq!(count_prefs.home_session_preview_limit(), 12);

        // Legacy out-of-range count falls back to default 5.
        fs::write(&file, r#"{"homeSessionCount":25}"#).unwrap();
        assert_eq!(PreferencesStore::load(&dir).get().home.counts.sessions, DEFAULT_HOME_SESSION_COUNT);

        // Explicit home overrides legacy homeSessionCount.
        fs::write(&file, r#"{"homeSessionCount":0,"home":{"counts":{"sessions":7}}}"#).unwrap();
        let explicit = PreferencesStore::load(&dir).get();
        assert!(!explicit.home.hidden.contains(&HomeModuleId::Sessions));
        assert_eq!(explicit.home.counts.sessions, 7);

        // Load normalization repairs duplicate/incomplete order, all-hidden, both-off activity, and invalid counts.
        fs::write(&file, r#"{"home":{"order":["models","models"],"hidden":["limits","tools","models","activity","sessions","devices"],"counts":{"tools":0,"models":99,"sessions":3,"devices":4},"activity":{"heatmap":false,"trend":false}}}"#).unwrap();
        let repaired = PreferencesStore::load(&dir).get();
        assert_eq!(repaired.home.order, vec![
            HomeModuleId::Models, HomeModuleId::Limits, HomeModuleId::Tools,
            HomeModuleId::Activity, HomeModuleId::Sessions, HomeModuleId::Devices,
        ]);
        assert_eq!(repaired.home.hidden, HomeModuleId::DEFAULT_HIDDEN);
        assert_eq!(repaired.home.counts.tools, DEFAULT_HOME_TOOL_COUNT);
        assert_eq!(repaired.home.counts.models, DEFAULT_HOME_MODEL_COUNT);
        assert!(repaired.home.activity.heatmap && repaired.home.activity.trend);

        // Save validation rejects out-of-range counts, all-hidden modules, and both-off activity.
        let store = PreferencesStore::load(&dir);
        let mut bad_count = Preferences::default();
        bad_count.home.counts.models = MAX_HOME_ITEM_COUNT + 1;
        assert!(store.save(bad_count).is_err());

        let mut zero_count = Preferences::default();
        zero_count.home.counts.tools = 0;
        assert!(store.save(zero_count).is_err());

        let mut all_hidden = Preferences::default();
        all_hidden.home.hidden = HomeModuleId::ALL.to_vec();
        assert!(store.save(all_hidden).is_err());

        let mut no_activity = Preferences::default();
        no_activity.home.activity = HomeActivitySettings { heatmap: false, trend: false };
        assert!(store.save(no_activity).is_err());

        let mut valid = Preferences::default();
        valid.home.counts.models = 8;
        valid.home.limits.hidden = vec![ToolId::Dsh];
        assert!(store.save(valid.clone()).is_ok());
        assert_eq!(PreferencesStore::load(&dir).get(), valid);

        let _ = fs::remove_file(&file);
        let _ = fs::remove_dir(&dir);
    }
}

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

pub const DEFAULT_HOME_SESSION_COUNT: u8 = 5;
pub const MAX_HOME_SESSION_COUNT: u8 = 20;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Preferences
{
    pub language: Language,
    pub statistics_range: StatisticsRange,
    pub home_session_count: u8,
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
            home_session_count: DEFAULT_HOME_SESSION_COUNT,
            collection: CollectionSettings::default(), quotas: QuotaSettings::default(), auto_update: true,
        }
    }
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
        let mut value: Preferences = fs::read(&file).ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default();
        if ![1, 2, 5, 15, 30].contains(&value.quotas.refresh_minutes)
        {
            value.quotas.refresh_minutes = QuotaSettings::default().refresh_minutes;
        }
        // Clamp out-of-range persisted counts back to the default preview limit.
        if value.home_session_count > MAX_HOME_SESSION_COUNT
        {
            value.home_session_count = DEFAULT_HOME_SESSION_COUNT;
        }
        Self { file, value: Mutex::new(value) }
    }

    pub fn get(&self) -> Preferences
    {
        *self.value.lock().expect("runtime settings")
    }

    pub fn save(&self, next: Preferences) -> Result<Preferences, String>
    {
        if ![1, 2, 5, 15, 30].contains(&next.quotas.refresh_minutes)
        {
            return Err("Invalid quota refresh frequency.".into());
        }
        if next.home_session_count > MAX_HOME_SESSION_COUNT
        {
            return Err("Invalid home session count.".into());
        }
        let mut value = self.value.lock().expect("runtime settings");
        let previous = *value;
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
            let serialized = serde_json::to_value(settings).unwrap();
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
            let serialized = serde_json::to_value(settings).unwrap();
            assert_eq!(serialized["statisticsRange"], key);
            assert_eq!(serde_json::from_value::<Preferences>(serialized).unwrap(), settings);
        }
    }

    #[test]
    fn home_session_count_defaults_to_five_and_validates_bounds()
    {
        assert_eq!(Preferences::default().home_session_count, DEFAULT_HOME_SESSION_COUNT);
        assert_eq!(serde_json::from_str::<Preferences>(r#"{"language":"en"}"#).unwrap().home_session_count, 5);
        for count in [0, 5, MAX_HOME_SESSION_COUNT]
        {
            let settings = Preferences { home_session_count: count, ..Preferences::default() };
            let serialized = serde_json::to_value(settings).unwrap();
            assert_eq!(serialized["homeSessionCount"], count);
            assert_eq!(serde_json::from_value::<Preferences>(serialized).unwrap(), settings);
        }

        let dir = std::env::temp_dir().join(format!("token-monitor-lite-settings-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("settings.json");
        fs::write(&file, r#"{"homeSessionCount":25}"#).unwrap();
        let store = PreferencesStore::load(&dir);
        assert_eq!(store.get().home_session_count, DEFAULT_HOME_SESSION_COUNT);
        assert!(store.save(Preferences { home_session_count: MAX_HOME_SESSION_COUNT + 1, ..Preferences::default() }).is_err());
        assert!(store.save(Preferences { home_session_count: 0, ..Preferences::default() }).is_ok());
        assert_eq!(PreferencesStore::load(&dir).get().home_session_count, 0);
        let _ = fs::remove_file(&file);
        let _ = fs::remove_dir(&dir);
    }
}

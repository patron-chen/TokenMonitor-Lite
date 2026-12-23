use std::{collections::BTreeMap, fs, io, path::{Path, PathBuf}, time::Duration};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{cache::Entry, model::TokenCounts};

mod aliases;

const SNAPSHOT: &str = include_str!("../resources/pricing-litellm.json");
pub(crate) const CHECK_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
// Bump when lookup rules change independently of the downloaded rates.
const ALIAS_VERSION: u32 = 3;

#[derive(Deserialize, Serialize)]
pub struct Pricing
{
    timestamp: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<String>,
    #[serde(default)]
    alias_version: u32,
    data: BTreeMap<String, Price>,
    #[serde(skip)]
    pub(crate) revision: [u8; 32],
    #[serde(skip)]
    pub(crate) cache_upgraded: bool,
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
struct Price
{
    #[serde(default)]
    litellm_provider: String,
    input_cost_per_token: Option<f64>,
    output_cost_per_token: Option<f64>,
    cache_read_input_token_cost: Option<f64>,
    cache_creation_input_token_cost: Option<f64>,
    reasoning_cost_per_token: Option<f64>,
    // Preserve the context tiers used by Tokscale when writing its shared catalog.
    #[serde(flatten)]
    tiers: BTreeMap<String, Option<f64>>,
}

fn provider(key: &str) -> &str
{
    // Tokscale strips litellm_provider. Its OpenAI and Anthropic keys are usually bare.
    if let Some((prefix, _)) = key.split_once('/') { return prefix; }
    if key.starts_with("claude-") { return "anthropic"; }
    if key.starts_with("gemini-") { return "gemini"; }
    if key.starts_with("deepseek-") { return "deepseek"; }
    if ["gpt-", "chat-", "codex-", "ft:", "o1", "o3", "o4", "computer-use-", "daybreak-"]
        .iter().any(|prefix| key.starts_with(prefix)) { return "openai"; }
    ""
}

impl Pricing
{
    pub(crate) fn path(config: &Path) -> PathBuf { config.join("cache/pricing-litellm.json") }

    pub(crate) fn parse(bytes: &[u8]) -> Option<Self>
    {
        let prices: Self = serde_json::from_slice(bytes).ok()?;
        prices.prepare()
    }

    pub(crate) fn downloaded(bytes: &[u8], models: usize) -> Option<Self>
    {
        let prices: Self = serde_json::from_slice(bytes).ok()?;
        if prices.data.len() != models || prices.source.is_some() { return None; }
        prices.prepare()
    }

    fn prepare(mut self) -> Option<Self>
    {
        self.data.retain(|key, price| {
            if price.litellm_provider.is_empty() { price.litellm_provider = provider(key).into(); }
            price.tiers.retain(|_, value| value.is_some());
            matches!(price.litellm_provider.as_str(), "openai" | "anthropic" | "gemini" | "deepseek" | "xai" | "zai")
                && (price.input_cost_per_token.is_some() || price.output_cost_per_token.is_some())
        });
        if self.timestamp == 0 || self.data.is_empty() { return None; }
        for price in self.data.values()
        {
            let base = [price.input_cost_per_token, price.output_cost_per_token, price.cache_read_input_token_cost,
                price.cache_creation_input_token_cost, price.reasoning_cost_per_token];
            if base.iter().chain(price.tiers.values()).flatten().any(|rate| !rate.is_finite() || *rate < 0.0) { return None; }
        }
        let original_count = self.data.len();
        self.add_release_aliases();
        self.cache_upgraded = self.alias_version != ALIAS_VERSION || self.data.len() != original_count;
        self.alias_version = ALIAS_VERSION;
        // A matcher upgrade must also reprice cached requests when the downloaded rates are unchanged.
        let canonical = serde_json::to_vec(&(self.alias_version, &self.data)).ok()?;
        self.revision = Sha256::digest(canonical).into();
        Some(self)
    }

    pub(crate) fn bundled() -> Self
    {
        Self::parse(SNAPSHOT.as_bytes()).expect("vendored pricing snapshot")
    }

    pub(crate) fn open(config: &Path) -> io::Result<Self>
    {
        if let Some(cached) = fs::read(Self::path(config)).ok().and_then(|raw| Self::parse(&raw))
        {
            // Share newly recognized names with the offline scanner without advancing the refresh clock.
            if cached.cache_upgraded
            {
                if let Err(error) = cached.save(config) { eprintln!("Could not share model aliases: {error}"); }
            }
            return Ok(cached);
        }
        let fallback = Self::bundled();
        fallback.save(config)?;
        Ok(fallback)
    }

    pub(crate) fn save(&self, config: &Path) -> io::Result<()>
    {
        let path = Self::path(config);
        fs::create_dir_all(config.join("cache"))?;
        let tmp = path.with_extension("tmp");
        let mut bytes = serde_json::to_vec(self)?;
        bytes.extend_from_slice(b"\r\n");
        fs::write(&tmp, bytes)?;
        fs::rename(tmp, path)
    }

    pub(crate) fn next_check(&self, now: u64) -> Duration
    {
        // A seeded snapshot has no successful online check yet.
        if self.source.is_some() || self.timestamp > now { return Duration::ZERO; }
        CHECK_INTERVAL.saturating_sub(Duration::from_secs(now - self.timestamp))
    }

    pub fn cost(&self, entry: &Entry) -> (Option<f64>, bool)
    {
        self.calculate(&entry.provider, &entry.model, entry.counts, entry.cost)
    }

    pub fn request_cost(&self, provider: &str, model: &str, counts: TokenCounts) -> (Option<f64>, bool)
    {
        self.calculate(provider, model, counts, 0.0)
    }

    fn calculate(&self, provider: &str, model: &str, counts: TokenCounts, report_cost: f64) -> (Option<f64>, bool)
    {
        if counts.total() == 0
        {
            return (Some(0.0), false);
        }
        let Some((price, exact)) = self.quote(provider, model) else { return (None, true) };
        let uses = [
            (counts.input, price.input_cost_per_token),
            (counts.output, price.output_cost_per_token),
            (counts.cache_read, price.cache_read_input_token_cost),
            (counts.cache_write, price.cache_creation_input_token_cost),
            (counts.reasoning, price.reasoning_cost_per_token.or(price.output_cost_per_token)),
        ];
        let mut missing = false;
        let mut known = None;
        for (count, rate) in uses
        {
            let count = count.unwrap_or(0);
            if count == 0 { continue; }
            if let Some(rate) = rate
            {
                known = Some(known.unwrap_or(0.0) + rate * count as f64);
            }
            else
            {
                missing = true;
            }
        }
        // Tokscale may fuzzy-match a different model. Keep its tier pricing only for an exact quote.
        if exact && !missing && report_cost.is_finite() && report_cost > 0.0
        {
            known = Some(report_cost);
        }
        (known, missing)
    }
}

#[cfg(test)]
mod tests
{
    use super::*;
    use serde_json::json;

    #[test]
    fn shared_cache_survives_restart_and_bad_downloads_and_falls_back_when_unreadable()
    {
        let root = std::env::temp_dir().join(format!("lite-pricing-{}", std::process::id()));
        let path = Pricing::path(&root);
        let seeded = Pricing::open(&root).unwrap();
        assert_eq!(seeded.next_check(seeded.timestamp), Duration::ZERO);
        let raw = br#"{"timestamp":100,"data":{
            "gpt-test":{"input_cost_per_token":0.5,"input_cost_per_token_above_272k_tokens":0.8},
            "gemini/gemini-4-neon":{"input_cost_per_token":0.25},
            "gemini/gemini-4-hydrogen":{"input_cost_per_token":0.15},
            "gemini/gemini-4-hydrogen-tiered-high":{"input_cost_per_token":0.2}
        }}"#;
        let downloaded = Pricing::downloaded(raw, 4).unwrap();
        downloaded.save(&root).unwrap();
        assert!(Pricing::downloaded(raw, 5).is_none());
        assert!(Pricing::downloaded(b"{}", 0).is_none());
        assert!(Pricing::downloaded(br#"{"timestamp":200,"data":{}}"#, 0).is_none());
        assert!(Pricing::downloaded(br#"{"timestamp":200,"data":{"gpt-test":{"input_cost_per_token":-1}}}"#, 1).is_none());
        let cache = Pricing::open(&root).unwrap();
        assert_eq!(cache.revision, downloaded.revision);
        assert_eq!(cache.next_check(110), CHECK_INTERVAL - Duration::from_secs(10));
        assert_eq!(cache.next_check(100 + CHECK_INTERVAL.as_secs()), Duration::ZERO);
        let one = TokenCounts { input: Some(1), ..TokenCounts::default() };
        assert_eq!(cache.request_cost("openai", "gpt-test", one), (Some(0.5), false));
        assert_eq!(cache.request_cost("google", "gemini-4-neon-control", one), (Some(0.25), false));
        assert_eq!(cache.request_cost("google", "gemini-4-hydrogen-tiered-high", one), (Some(0.2), false));
        assert_eq!(cache.request_cost("openai", "gemini-4-neon-control", one), (None, true));
        let shared: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(shared["data"]["gpt-test"]["input_cost_per_token_above_272k_tokens"], 0.8);
        fs::write(&path, b"{").unwrap();
        assert_eq!(Pricing::open(&root).unwrap().revision, seeded.revision);
        fs::remove_file(path).unwrap();
        fs::remove_dir(root.join("cache")).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn revision_tracks_rates_not_download_times_or_model_order()
    {
        let first = Pricing::parse(br#"{"timestamp":10,"data":{"gpt-a":{"input_cost_per_token":1},"gpt-b":{"output_cost_per_token":2}}}"#).unwrap();
        let same = Pricing::parse(br#"{"timestamp":50,"data":{"gpt-b":{"output_cost_per_token":2},"gpt-a":{"input_cost_per_token":1}}}"#).unwrap();
        let changed = Pricing::parse(br#"{"timestamp":50,"data":{"gpt-b":{"output_cost_per_token":3},"gpt-a":{"input_cost_per_token":1}}}"#).unwrap();
        assert_eq!(first.revision, same.revision);
        assert_ne!(same.revision, changed.revision);
    }

    #[test]
    fn upgrades_shared_aliases_once_and_keeps_the_original_refresh_time()
    {
        let root = std::env::temp_dir().join(format!("lite-aliases-{}", std::process::id()));
        let path = Pricing::path(&root);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let raw = br#"{"timestamp":100,"data":{
            "gemini/gemini-5.1-example-eap":{"input_cost_per_token":0.5},
            "gemini/gemini-example":{"input_cost_per_token":0.5}
        }}"#;
        fs::write(&path, raw).unwrap();
        let upgraded = Pricing::open(&root).unwrap();
        assert!(upgraded.cache_upgraded);
        assert_eq!(upgraded.next_check(110), CHECK_INTERVAL - Duration::from_secs(10));
        let saved: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["data"]["gemini/gemini-5.1-example"]["input_cost_per_token"], 0.5);
        let reopened = Pricing::open(&root).unwrap();
        assert!(!reopened.cache_upgraded);
        assert_eq!(reopened.revision, Pricing::downloaded(raw, 2).unwrap().revision);
        let one = TokenCounts { input: Some(1), ..TokenCounts::default() };
        for suffix in ["", "-control", "-tiered-medium", "-extra-low", "-xhigh", "-eap-high"]
        {
            let model = format!("gemini-5.1-example{suffix}");
            assert_eq!(reopened.request_cost("google-ai-studio", &model, one), (Some(0.5), false));
        }
        fs::remove_file(path).unwrap();
        fs::remove_dir(root.join("cache")).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn helium_uses_the_published_name_only_when_the_versioned_quote_is_unambiguous()
    {
        // Antigravity kept the versioned name after LiteLLM dropped gemini-4-helium-eap.
        let cached = Pricing::parse(br#"{"timestamp":100,"alias_version":2,"data":{
            "gemini/gemini-helium":{"input_cost_per_token":0.1}
        }}"#).unwrap();
        let one = TokenCounts { input: Some(1), ..Default::default() };
        assert_eq!(cached.request_cost("google", "gemini-4-helium", one), (Some(0.1), false));
        assert!(cached.cache_upgraded);
        assert!(cached.data["gemini/gemini-4-helium"] == cached.data["gemini/gemini-helium"]);
        assert_eq!(cached.request_cost("gemini", "gemini-5-helium", one), (None, true));
        assert_eq!(cached.request_cost("openai", "gemini-4-helium", one), (None, true));

        let conflict = Pricing::parse(br#"{"timestamp":101,"data":{
            "gemini/gemini-helium":{"input_cost_per_token":0.1},
            "gemini/gemini-4-helium-eap":{"input_cost_per_token":0.2}
        }}"#).unwrap();
        assert_eq!(conflict.request_cost("gemini", "gemini-4-helium", one), (None, true));
        let exact = Pricing::parse(br#"{"timestamp":102,"data":{
            "gemini/gemini-helium":{"input_cost_per_token":0.1},
            "gemini/gemini-4-helium":{"input_cost_per_token":0.3}
        }}"#).unwrap();
        assert_eq!(exact.request_cost("gemini", "gemini-4-helium", one), (Some(0.3), false));
    }

    #[test]
    fn flash_experiment_suffixes_keep_the_exact_release_and_distinct_specialized_prices()
    {
        let prices = Pricing::parse(br#"{"timestamp":100,"data":{
            "gemini/gemini-3.8-flash":{"input_cost_per_token":7.5e-7},
            "gemini/gemini-3.8-flash-cyber":{"input_cost_per_token":1.5e-6},
            "gemini/gemini-3-flash-preview":{"input_cost_per_token":1e-6},
            "gemini/gemini-4-neon":{"input_cost_per_token":3e-6}
        }}"#).unwrap();
        let million = TokenCounts { input: Some(1_000_000), ..TokenCounts::default() };
        for variant in ["n", "h", "k", "tiered", "tiered-high"]
        {
            let model = format!("gemini-3.8-flash-{variant}");
            assert_eq!(prices.request_cost("google", &model, million), (Some(0.75), false));
        }
        assert_eq!(prices.request_cost("google", "gemini-3.8-flash-cyber", million), (Some(1.5), false));
        for model in ["gemini-3-flash-a", "gemini-3.8-flash-new", "gemini-4-neon-h"]
        {
            assert_eq!(prices.request_cost("google", model, million), (None, true));
        }
    }

    #[test]
    fn gemini_variants_respect_explicit_quotes_and_reject_ambiguous_or_unrelated_models()
    {
        let prices = Pricing::parse(br#"{"timestamp":100,"data":{
            "gemini/gemini-5-alpha-eap":{"input_cost_per_token":0.1},
            "gemini/gemini-alpha":{"input_cost_per_token":0.2},
            "gemini/gemini-5-beta-eap":{"input_cost_per_token":0.1},
            "gemini/gemini-5-beta-preview":{"input_cost_per_token":0.2},
            "gemini/gemini-5-gamma-preview":{"input_cost_per_token":0.1},
            "gemini-5-gamma":{"input_cost_per_token":0.3},
            "gemini/gemini-5-gamma-high":{"input_cost_per_token":0.4}
        }}"#).unwrap();
        let one = TokenCounts { input: Some(1), ..TokenCounts::default() };
        for model in ["gemini-5-alpha", "gemini-5-beta-high", "gemini-6-alpha", "gemini-5-gamma-unknown"]
        {
            assert_eq!(prices.request_cost("google", model, one), (None, true), "{model}");
        }
        assert_eq!(prices.request_cost("gemini", "gemini-5-gamma", one), (Some(0.3), false));
        assert_eq!(prices.request_cost("gemini", "gemini-5-gamma-high", one), (Some(0.4), false));
        assert_eq!(prices.request_cost("openai", "gemini-5-gamma-control", one), (None, true));
        let row: Entry = serde_json::from_value(json!({
            "client":"antigravity","model":"gemini-5-gamma-control","provider":"google","input":1,"cost":9.0
        })).unwrap();
        assert_eq!(prices.cost(&row), (Some(0.3), false));
    }

    #[test]
    fn codex_and_antigravity_resolve_the_same_model_variants_for_reports_and_requests()
    {
        let prices = Pricing::parse(br#"{"timestamp":100,"data":{
            "gpt-6.3-astra":{"input_cost_per_token":0.11},
            "gpt-5.3-codex":{"input_cost_per_token":0.12},
            "gpt-5.3-codex-mini":{"input_cost_per_token":0.13},
            "openai/gpt-oss-120b":{"input_cost_per_token":0.14},
            "claude-opus-4-6":{"input_cost_per_token":0.21},
            "claude-opus-4-6-thinking":{"input_cost_per_token":0.22},
            "anthropic/claude-sonnet-4-5-20250929":{"input_cost_per_token":0.23},
            "gpt-7-test-2026-12-01":{"input_cost_per_token":0.31},
            "gpt-7-test-2026-12-02":{"input_cost_per_token":0.31},
            "o3-mini":{"input_cost_per_token":0.41}
        }}"#).unwrap();
        for (client, provider, model, expected) in [
            ("codex", "openai", "gpt-6.3-astra-xhigh", 0.11),
            ("codex", "openai-codex", "openai/gpt-6-3-astra-fast", 0.11),
            ("codex", "openai", "gpt-5.3-codex-2026-12-01-high", 0.12),
            ("codex", "openai", "gpt-5.3-codex-mini-latest", 0.13),
            ("codex", "openai", "gpt-7-test-ultrafast", 0.31),
            ("codex", "openai", "o3-mini-medium", 0.41),
            ("antigravity-extension", "openai", "gpt-oss-120b-tiered-high", 0.14),
            ("antigravity-cli", "openai", "gpt-6.3-astra-preview", 0.11),
            ("antigravity-extension", "anthropic", "claude-opus-4.6-20260205", 0.21),
            ("antigravity-cli", "anthropic", "claude-opus-4.6-thinking-high", 0.22),
            ("antigravity-cli", "anthropic", "anthropic/Claude-Sonnet-4.5-thinking", 0.23),
        ]
        {
            let row: Entry = serde_json::from_value(json!({
                "client":client, "provider":provider, "model":model, "input":1, "cost":99
            })).unwrap();
            assert_eq!(prices.request_cost(provider, model, row.counts), (Some(expected), false), "{model}");
            assert_eq!(prices.cost(&row), (Some(expected), false), "{model}");
        }
    }

    #[test]
    fn never_collapses_distinct_skus_providers_or_conflicting_snapshots()
    {
        let prices = Pricing::parse(br#"{"timestamp":100,"data":{
            "gpt-5.3-codex":{"input_cost_per_token":0.1},
            "gpt-5.3-codex-high":{"input_cost_per_token":0.2},
            "gpt-oss-120b":{"input_cost_per_token":0.3},
            "claude-opus-4-6":{"input_cost_per_token":0.4},
            "claude-sonnet-5-20261020":{"input_cost_per_token":0.5,"cache_read_input_token_cost":0.1},
            "claude-sonnet-5-20261021":{"input_cost_per_token":0.5,"cache_read_input_token_cost":0.2},
            "gpt-7-test-eap":{"input_cost_per_token":0.6},
            "gpt-7-test-preview":{"input_cost_per_token":0.7}
        }}"#).unwrap();
        let one = TokenCounts { input: Some(1), ..TokenCounts::default() };
        assert_eq!(prices.request_cost("openai", "gpt-5.3-codex-high", one), (Some(0.2), false));
        for model in ["gpt-5.3-codex-max", "gpt-5.3-codex-spark", "gpt-5.3-codex-mini", "gpt-5.3-codex-new",
            "gpt-5.3-codex-2026-02-31", "gpt-5.4-codex", "gpt-oss-20b-high", "gpt-7-test", "codex-auto-review",
            "anthropic/gpt-5.3-codex-high", "claude-opus-4.6-thinking"]
        {
            assert_eq!(prices.request_cost("openai", model, one), (None, true), "{model}");
        }
        for model in ["claude-opus-4.7-thinking", "claude-sonnet-5-high", "claude-opus-4.6-pro", "gpt-5.3-codex"]
        {
            assert_eq!(prices.request_cost("anthropic", model, one), (None, true), "{model}");
        }
        let cached = TokenCounts { cache_read: Some(1), ..one };
        assert_eq!(prices.request_cost("anthropic", "claude-opus-4.6-thinking", cached), (Some(0.4), true));
    }

    #[test]
    fn prices_astra_and_antigravity_variants_at_standard_rates()
    {
        let prices = Pricing::bundled();
        let counts = TokenCounts {
            input: Some(1_000_000), cache_read: Some(1_000_000), output: Some(600_000),
            reasoning: Some(400_000), ..TokenCounts::default()
        };
        for (provider, model, expected) in [
            ("openai", "gpt-6.3-astra", 48.40),
            ("google", "gemini-4-neon-control", 18.15),
            ("gemini", "gemini-4-hydrogen-tiered-high", 9.075),
            ("google", "gemini-4-helium", 9.075),
        ]
        {
            let (cost, missing) = prices.request_cost(provider, model, counts);
            assert!(!missing && (cost.unwrap() - expected).abs() < 1e-9, "{model}");
        }
        assert_eq!(prices.request_cost("gemini", "gemini-4-neon-unknown", counts), (None, true));
    }

    #[test]
    fn pinned_price_and_unknown_remain_distinguishable()
    {
        let table = Pricing::bundled();
        let mut row: Entry = serde_json::from_value(json!({
            "client":"codex","model":"gpt-5.4","provider":"openai",
            "input":80,"cacheRead":20,"output":6,"reasoning":4,"cost":0.000355
        })).unwrap();
        assert_eq!(table.cost(&row), (Some(row.cost), false));
        row.model = "not-a-priced-fixture".into();
        assert_eq!(table.cost(&row), (None, true));
    }
}

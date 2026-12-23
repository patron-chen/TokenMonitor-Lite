use std::collections::BTreeMap;

use chrono::NaiveDate;

use super::{Price, Pricing};
use crate::model::effort_suffix;

fn billing_provider(provider: &str) -> &str
{
    match provider
    {
        "google" | "google-ai-studio" => "gemini",
        "codex" | "openai-codex" => "openai",
        provider => provider,
    }
}

fn model_id<'a>(provider: &str, key: &'a str) -> Option<&'a str>
{
    let model = match key.split_once('/')
    {
        Some((prefix, id)) if billing_provider(prefix) == provider => id,
        Some(_) => return None,
        None => key,
    };
    let supported = match provider
    {
        "openai" => model.starts_with("gpt-") || model.starts_with("codex-")
            || matches!(model.split('-').next(), Some("o1" | "o3" | "o4")),
        "anthropic" => model.starts_with("claude-"),
        "gemini" => model.starts_with("gemini-"),
        _ => false,
    };
    supported.then_some(model)
}

fn gemini_release(model: &str) -> Option<(&str, &str)>
{
    let (version, name) = model.strip_prefix("gemini-")?.split_once('-')?;
    version.split('.').all(|part| part.parse::<u32>().is_ok()).then_some((version, name))
}

fn spelling(model: &str) -> String
{
    if model.starts_with("claude-") { return model.replace('.', "-"); }
    // Only join numeric GPT version components. A snapshot date or context size is not a minor version.
    if let Some((major, rest)) = model.strip_prefix("gpt-").and_then(|id| id.split_once('-'))
    {
        let minor = rest.split('-').next().unwrap_or_default();
        if major.parse::<u32>().is_ok() && minor.len() <= 2 && minor.parse::<u32>().is_ok()
        {
            return format!("gpt-{major}.{rest}");
        }
    }
    model.to_owned()
}

fn release_base<'a>(provider: &str, model: &'a str) -> Option<&'a str>
{
    let (base, tag) = model.rsplit_once('-')?;
    if matches!(tag, "eap" | "preview" | "latest") { return Some(base); }
    if provider == "gemini" { return None; }
    let (length, format) = match tag.len()
    {
        8 => (8, "%Y%m%d"),
        2 => (10, "%Y-%m-%d"),
        _ => return None,
    };
    let offset = model.len().checked_sub(length)?;
    NaiveDate::parse_from_str(model.get(offset..)?, format).ok()?;
    model.get(..offset)?.strip_suffix('-')
}

fn variant_base<'a>(provider: &str, model: &'a str) -> Option<&'a str>
{
    let (base, tag) = model.rsplit_once('-')?;
    if matches!(tag, "control" | "tiered") { return Some(base); }
    if provider == "anthropic" && tag == "thinking" { return Some(base); }
    // Service speed affects Codex quota calibration separately from the API base price.
    if provider == "openai" && matches!(tag, "fast" | "ultrafast") { return Some(base); }
    if provider == "gemini" && tag.len() == 1 && tag.as_bytes()[0].is_ascii_lowercase()
        && gemini_release(base).is_some_and(|(version, name)| name == "flash" && version.contains('.'))
    {
        return Some(base);
    }
    if let Some(level) = effort_suffix(model)
    {
        // Codex Max is a distinct model, even if the catalog only lists regular Codex.
        if provider == "openai" && level == "max" { return None; }
        return model.strip_suffix(level)?.strip_suffix('-');
    }
    release_base(provider, model)
}

impl Pricing
{
    fn exact(&self, provider: &str, model: &str) -> Option<&Price>
    {
        let get = |id: &str| self.data.get(id).filter(|price| price.litellm_provider == provider);
        get(&format!("{provider}/{model}")).or_else(|| get(model))
    }

    pub(super) fn quote(&self, provider: &str, model: &str) -> Option<(&Price, bool)>
    {
        let provider = billing_provider(provider);
        if let Some(price) = self.exact(provider, model) { return Some((price, true)); }
        let normalized = model.trim().to_ascii_lowercase();
        let id = spelling(model_id(provider, &normalized)?);
        let mut candidate = id.as_str();
        loop
        {
            // Check each more specific name first, including explicitly priced thinking variants.
            if let Some(price) = self.exact(provider, candidate) { return Some((price, false)); }
            candidate = variant_base(provider, candidate)?;
        }
    }

    pub(super) fn add_release_aliases(&mut self)
    {
        // Derive shared base names only when all release quotes agree, including cache and context rates.
        let mut aliases = BTreeMap::new();
        for (key, price) in &self.data
        {
            let provider = price.litellm_provider.as_str();
            let Some(model) = model_id(provider, key) else { continue };
            let id = match (provider, model)
            {
                // Antigravity still logs the versioned name after LiteLLM retired gemini-4-helium-eap.
                ("gemini", "gemini-helium") => "gemini-4-helium".to_owned(),
                _ => spelling(model),
            };
            let mut base = id.as_str();
            loop
            {
                if base != model && self.exact(provider, base).is_none()
                {
                    let candidate = aliases.entry(format!("{provider}/{base}")).or_insert(Some(price));
                    // Reject a conflicting short quote even when there is only one versioned release.
                    let short = gemini_release(base).and_then(|(_, name)| self.exact(provider, &format!("gemini-{name}")));
                    if *candidate != Some(price) || short.is_some_and(|other| other != price)
                    {
                        *candidate = None;
                    }
                }
                let Some(next) = release_base(provider, base) else { break };
                if provider == "gemini" && gemini_release(next).is_none() { break; }
                base = next;
            }
        }
        let additions: Vec<_> = aliases.into_iter().filter_map(|(key, price)| Some((key, price?.clone()))).collect();
        self.data.extend(additions);
    }
}

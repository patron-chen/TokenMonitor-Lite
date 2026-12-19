use std::collections::{HashMap, HashSet};

use super::{Amount, MIN_POINTS};

#[derive(Clone, Copy)]
pub(super) struct Request
{
    pub at: i64,
    pub amount: Amount,
    pub model: Option<usize>,
    pub speed_factor: f64,
}

impl Request
{
    pub(super) fn billable(&self) -> bool { self.speed_factor > 0.0 && self.amount.tokens > 0 }

    pub(super) fn priced(&self) -> bool { !self.amount.missing && self.amount.usd.is_some() }

    // Filter individual requests before summing. A partial component cost is not a full request price.
    pub(super) fn forecast_amount(&self) -> Amount
    {
        if self.priced() { self.amount } else { Amount { tokens: self.amount.tokens, usd: None, missing: true } }
    }
}

// Included allowance at the same model's Standard speed, per the 2026-11-21 speed table.
// https://learn.chatgpt.com/docs/pricing#speed-multipliers
fn included_speed(model: &str, tier: &str) -> Option<f64>
{
    match (tier, model)
    {
        ("standard" | "default", _) => Some(1.0),
        ("fast" | "priority", "gpt-6.2-astra" | "gpt-6.2-sol") => Some(2.0),
        ("fast" | "priority", "gpt-6.1-sol" | "gpt-6.1-terra" | "gpt-6-astra" | "gpt-6-sol" | "gpt-6-luna") => Some(2.5),
        ("ultrafast", "gpt-6.2-astra" | "gpt-6.2-sol") => Some(6.0),
        ("ultrafast", "gpt-6-astra" | "gpt-6.1-sol") => Some(8.0),
        _ => None,
    }
}

#[derive(Default)]
pub(super) struct Models
{
    ids: HashMap<(String, Option<String>), usize>,
    names: Vec<String>,
}

impl Models
{
    fn name(&self, id: Option<usize>) -> &str
    {
        id.and_then(|id| self.names.get(id)).map_or("unknown", String::as_str)
    }

    pub(super) fn names(&self, ids: &HashSet<Option<usize>>) -> Vec<String>
    {
        // The same model can have several learned rates for different service tiers.
        let mut names: Vec<_> = ids.iter().map(|&id| self.name(id).to_owned()).collect();
        names.sort_unstable();
        names.dedup();
        names
    }

    pub(super) fn shares(&self, requests: &[Request], total: u64) -> Vec<(String, f64)>
    {
        // Show raw Token shares across tiers. Speed factors only affect the predicted quota drop.
        let mut tokens = HashMap::new();
        for r in requests.iter().filter(|r| r.billable())
        {
            *tokens.entry(self.name(r.model)).or_insert(0u64) += r.amount.tokens;
        }
        let mut sorted: Vec<_> = tokens.into_iter().collect();
        sorted.sort_unstable_by_key(|&(name, count)| (std::cmp::Reverse(count), name));
        sorted.into_iter().map(|(name, count)| (name.to_owned(), count as f64 / total as f64)).collect()
    }

    pub(super) fn identify(&mut self, tool: &str, model: &str, tier: Option<&str>) -> (Option<usize>, f64)
    {
        let model = model.trim().to_ascii_lowercase();
        if tool == "codex" && model == "codex-auto-review" { return (None, 0.0); }
        if matches!(model.as_str(), "" | "unknown" | "auto") { return (None, 1.0); }
        let tier = tier.unwrap_or("").trim().to_ascii_lowercase();
        // A missing/undocumented Codex tier learns its own observed rate. Never assume it was Standard.
        let factor = if tool == "codex" { included_speed(&model, &tier) } else { Some(1.0) };
        let model = *self.ids.entry((model, factor.is_none().then_some(tier))).or_insert_with_key(|(name, _)| {
            self.names.push(name.clone());
            self.names.len() - 1
        });
        (Some(model), factor.unwrap_or(1.0))
    }
}

#[derive(Default)]
pub(super) struct Workload
{
    pub amount: Amount,
    pub calls: usize,
    units: HashMap<usize, f64>,
    unknown: bool,
}

impl Workload
{
    pub(super) fn from_requests<'a>(events: impl Iterator<Item = &'a Request>) -> Self
    {
        let mut result = Self::default();
        for event in events.filter(|event| event.billable())
        {
            result.amount.add(event.forecast_amount());
            result.calls += 1;
            if let Some(model) = event.model
            {
                *result.units.entry(model).or_default() += event.amount.tokens as f64 * event.speed_factor;
            }
            else { result.unknown = true; }
        }
        result
    }
}

#[derive(Clone, Copy, Default)]
struct Rate
{
    points: f64,
    units: f64,
    intervals: usize,
}

impl Rate
{
    fn supported(self) -> bool { self.intervals >= 2 && self.points + 1e-9 >= MIN_POINTS && self.units > 0.0 }
}

#[derive(Default)]
pub(super) struct GroupRate
{
    points: f64,
    tokens: u64,
}

impl GroupRate
{
    pub(super) fn observe(&mut self, work: &Workload, drop: f64)
    {
        self.points += drop;
        self.tokens += work.amount.tokens;
    }

    // Use the group's measured rate when individual models lack reliable isolated observations.
    pub(super) fn predict_points(&self, mix: &Workload) -> Option<f64>
    {
        if self.points + 1e-9 < MIN_POINTS || self.tokens == 0 { return None; }
        Some(mix.amount.tokens as f64 * self.points / self.tokens as f64)
    }
}

#[derive(Default)]
pub(super) struct Calibration
{
    pub amount: Amount,
    pub points: f64,
    rates: HashMap<usize, Rate>,
}

impl Calibration
{
    pub(super) fn observe(&mut self, work: &Workload, drop: f64)
    {
        if work.amount.tokens == 0 { return; }
        self.amount.add(work.amount);
        self.points += drop;
        // Shared pools expose one percentage. A mixed interval cannot identify which model caused the drop.
        if work.unknown || work.units.len() != 1 { return; }
        for (&model, &units) in &work.units
        {
            let rate = self.rates.entry(model).or_default();
            rate.units += units;
            rate.points += drop;
            rate.intervals += 1;
        }
    }

    pub(super) fn predict_points(&self, history: &Self, recent: &Workload) -> Option<f64>
    {
        if recent.unknown { return None; }
        let mut points = 0.0;
        for (model, units) in &recent.units
        {
            let mut rate = self.rates.get(model).copied().unwrap_or_default();
            if !rate.supported()
            {
                let old = history.rates.get(model)?;
                rate.units += old.units;
                rate.points += old.points;
                rate.intervals += old.intervals;
                if !rate.supported() { return None; }
            }
            points += units * rate.points / rate.units;
        }
        (points > 0.0).then_some(points)
    }
}

#[derive(Default)]
pub(super) struct Validation
{
    intervals: usize,
    model_error: f64,
    average_error: f64,
}

impl Validation
{
    // Score both methods before adding this interval to their training data.
    pub(super) fn compare(&mut self, work: &Workload, actual: f64, current: &Calibration, history: &Calibration)
    {
        let Some(predicted) = current.predict_points(history, work) else { return };
        let average = if current.points + 1e-9 >= MIN_POINTS { current } else { history };
        if average.points + 1e-9 < MIN_POINTS || average.amount.tokens == 0 { return; }
        let pooled = work.amount.tokens as f64 * average.points / average.amount.tokens as f64;
        self.model_error += (predicted - actual).abs();
        self.average_error += (pooled - actual).abs();
        self.intervals += 1;
    }

    pub(super) fn accepted(&self) -> bool
    {
        self.intervals >= 3 && self.model_error <= self.average_error + 1e-9
    }
}

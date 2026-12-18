use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::{DateTime, Datelike, Duration, FixedOffset, NaiveDate, TimeZone, Utc};
use derive_setters::Setters;
use serde::{Deserialize, Serialize};

use crate::{Context, ContextMessage, ConversationId, Usage};

/// Supported time windows for spend estimation and reporting.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CostPeriod {
    /// Rolling last 24 hours.
    Last24Hours,
    /// Rolling last 7 days.
    Last7Days,
    /// Rolling last 30 days.
    #[default]
    Last30Days,
    /// Rolling last 90 days.
    Last90Days,
    /// Calendar month-to-date in the user's local timezone.
    CurrentMonth,
    /// All recorded history.
    AllTime,
}

impl CostPeriod {
    /// Parses a user-supplied period identifier such as `24h`, `7d`, `30d`,
    /// `90d`, `month`, or `all`.
    ///
    /// # Arguments
    ///
    /// * `value` - Case-insensitive period name or alias.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "24h" | "24hr" | "24hrs" | "1d" | "day" | "today" => Some(Self::Last24Hours),
            "7d" | "7day" | "7days" | "week" | "1w" => Some(Self::Last7Days),
            "30d" | "30day" | "30days" => Some(Self::Last30Days),
            "90d" | "90day" | "90days" | "quarter" | "3m" => Some(Self::Last90Days),
            "month" | "mtd" | "this-month" | "thismonth" | "monthly" | "mo" => {
                Some(Self::CurrentMonth)
            }
            "all" | "all-time" | "alltime" | "total" => Some(Self::AllTime),
            _ => None,
        }
    }

    /// Returns the five core summary windows displayed in the spend overview.
    pub fn standard_windows() -> [Self; 5] {
        [
            Self::Last24Hours,
            Self::Last7Days,
            Self::Last30Days,
            Self::Last90Days,
            Self::CurrentMonth,
        ]
    }

    /// Returns all six supported windows including `AllTime`, in display order.
    pub fn all_windows() -> [Self; 6] {
        [
            Self::Last24Hours,
            Self::Last7Days,
            Self::Last30Days,
            Self::Last90Days,
            Self::CurrentMonth,
            Self::AllTime,
        ]
    }

    /// Returns the canonical lowercase key for this period (`24h`, `7d`, `30d`,
    /// `90d`, `month`, `all`).
    pub fn key(&self) -> &'static str {
        match self {
            Self::Last24Hours => "24h",
            Self::Last7Days => "7d",
            Self::Last30Days => "30d",
            Self::Last90Days => "90d",
            Self::CurrentMonth => "month",
            Self::AllTime => "all",
        }
    }

    /// Returns space-separated aliases indexed for interactive fuzzy search.
    pub fn search_terms(&self) -> &'static str {
        match self {
            Self::Last24Hours => "24h 24hr 1d today day last 24 hours",
            Self::Last7Days => "7d 7days week 1w last 7 days",
            Self::Last30Days => "30d 30days last 30 days",
            Self::Last90Days => "90d 90days quarter 3m last 90 days",
            Self::CurrentMonth => "month mtd this-month monthly mo",
            Self::AllTime => "all all-time total lifetime",
        }
    }

    /// Returns a human-readable label for this window.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Last24Hours => "Last 24 Hours",
            Self::Last7Days => "Last 7 Days",
            Self::Last30Days => "Last 30 Days",
            Self::Last90Days => "Last 90 Days",
            Self::CurrentMonth => "This Month",
            Self::AllTime => "All Time",
        }
    }

    /// Returns a compact short label for headers and KPI strips.
    pub fn short_label(&self) -> &'static str {
        match self {
            Self::Last24Hours => "24h",
            Self::Last7Days => "7d",
            Self::Last30Days => "30d",
            Self::Last90Days => "90d",
            Self::CurrentMonth => "Month",
            Self::AllTime => "All",
        }
    }

    /// Computes the inclusive UTC start timestamp for this period relative to
    /// `now` and `tz_offset_secs`. Returns `None` for `AllTime`.
    ///
    /// # Arguments
    ///
    /// * `now` - Reference UTC timestamp.
    /// * `tz_offset_secs` - Local timezone offset in seconds east of UTC.
    pub fn start_utc(&self, now: DateTime<Utc>, tz_offset_secs: i32) -> Option<DateTime<Utc>> {
        match self {
            Self::Last24Hours => Some(now - Duration::hours(24)),
            Self::Last7Days => Some(now - Duration::days(7)),
            Self::Last30Days => Some(now - Duration::days(30)),
            Self::Last90Days => Some(now - Duration::days(90)),
            Self::CurrentMonth => Some(month_start_utc(now, tz_offset_secs)),
            Self::AllTime => None,
        }
    }

    /// Computes the UTC start and end bounds of the immediately preceding
    /// comparison window, when a symmetric prior window exists.
    ///
    /// # Arguments
    ///
    /// * `now` - Reference UTC timestamp.
    /// * `tz_offset_secs` - Local timezone offset in seconds east of UTC.
    pub fn prior_bounds(
        &self,
        now: DateTime<Utc>,
        tz_offset_secs: i32,
    ) -> Option<(DateTime<Utc>, DateTime<Utc>)> {
        let current_start = self.start_utc(now, tz_offset_secs)?;
        match self {
            Self::Last24Hours => Some((current_start - Duration::hours(24), current_start)),
            Self::Last7Days => Some((current_start - Duration::days(7), current_start)),
            Self::Last30Days => Some((current_start - Duration::days(30), current_start)),
            Self::Last90Days => Some((current_start - Duration::days(90), current_start)),
            Self::CurrentMonth => {
                let elapsed = now.signed_duration_since(current_start);
                let prev_month_start = prev_month_start_utc(now, tz_offset_secs);
                let prev_month_same_point = (prev_month_start + elapsed).min(current_start);
                Some((prev_month_start, prev_month_same_point))
            }
            Self::AllTime => None,
        }
    }

    /// Returns the minimum UTC timestamp required from storage to compute all
    /// standard windows plus prior-period comparisons for the focused period.
    ///
    /// # Arguments
    ///
    /// * `now` - Reference UTC timestamp.
    /// * `tz_offset_secs` - Local timezone offset in seconds east of UTC.
    pub fn required_history_since(
        &self,
        now: DateTime<Utc>,
        tz_offset_secs: i32,
    ) -> Option<DateTime<Utc>> {
        if *self == Self::AllTime {
            return None;
        }
        // Fetch 180 days so 90-day and prior-90-day trend comparison both have
        // complete coverage, with a 1-day buffer for timezone boundaries.
        let history_180d = now - Duration::days(181);
        let prev_month = prev_month_start_utc(now, tz_offset_secs) - Duration::days(1);
        Some(history_180d.min(prev_month))
    }
}

/// Indicates how dollar spend was determined for a turn, model, or window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CostSource {
    /// All turns had exact API-reported dollar costs.
    Reported,
    /// All turns were estimated from token counts and the built-in model rate
    /// catalog.
    Estimated,
    /// Combination of API-reported costs and rate-catalog estimates.
    Mixed,
    /// No cost could be computed because neither reported cost nor model
    /// pricing was available.
    #[default]
    Unknown,
}

impl CostSource {
    /// Combines two cost sources into an aggregate source classification.
    pub fn combine(self, other: Self) -> Self {
        match (self, other) {
            (a, b) if a == b => a,
            (Self::Unknown, other) | (other, Self::Unknown) => other,
            _ => Self::Mixed,
        }
    }

    /// Returns a compact display label describing the cost source.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Reported => "exact",
            Self::Estimated => "~est",
            Self::Mixed => "mixed",
            Self::Unknown => "unpriced",
        }
    }
}

/// Published per-million-token pricing for a model in USD.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct ModelPricing {
    /// USD per 1,000,000 uncached input tokens.
    pub input_per_million: f64,
    /// USD per 1,000,000 cache-read input tokens.
    pub cached_input_per_million: f64,
    /// USD per 1,000,000 output/completion tokens.
    pub output_per_million: f64,
}

impl ModelPricing {
    /// Creates a new `ModelPricing` entry in USD per million tokens.
    ///
    /// # Arguments
    ///
    /// * `input_per_million` - Cost per 1M uncached input tokens.
    /// * `cached_input_per_million` - Cost per 1M cached input tokens.
    /// * `output_per_million` - Cost per 1M completion tokens.
    pub const fn new(
        input_per_million: f64,
        cached_input_per_million: f64,
        output_per_million: f64,
    ) -> Self {
        Self {
            input_per_million,
            cached_input_per_million,
            output_per_million,
        }
    }

    /// Estimates USD cost from token counts, assuming `prompt_tokens` includes
    /// `cached_tokens`.
    ///
    /// # Arguments
    ///
    /// * `prompt_tokens` - Total prompt/input tokens including cache reads.
    /// * `cached_tokens` - Cache-read subset of `prompt_tokens`.
    /// * `completion_tokens` - Output/completion tokens generated.
    pub fn estimate_cost(
        &self,
        prompt_tokens: u64,
        cached_tokens: u64,
        completion_tokens: u64,
    ) -> f64 {
        let cached = cached_tokens.min(prompt_tokens);
        let uncached = prompt_tokens.saturating_sub(cached);
        let uncached_cost = (uncached as f64 / 1_000_000.0) * self.input_per_million;
        let cached_cost = (cached as f64 / 1_000_000.0) * self.cached_input_per_million;
        let output_cost = (completion_tokens as f64 / 1_000_000.0) * self.output_per_million;
        uncached_cost + cached_cost + output_cost
    }

    /// Estimates USD saved by prompt caching compared to paying full input
    /// rates for cached tokens.
    ///
    /// # Arguments
    ///
    /// * `prompt_tokens` - Total prompt/input tokens including cache reads.
    /// * `cached_tokens` - Cache-read subset of `prompt_tokens`.
    pub fn estimate_cache_savings(&self, prompt_tokens: u64, cached_tokens: u64) -> f64 {
        let cached = cached_tokens.min(prompt_tokens);
        let delta = (self.input_per_million - self.cached_input_per_million).max(0.0);
        (cached as f64 / 1_000_000.0) * delta
    }
}

/// Looks up estimated USD per-million-token pricing for a model identifier.
///
/// Strips common provider prefixes (such as `anthropic/`, `openai/`,
/// `openrouter/`, `us.`, `vertex/`, `bedrock/`) and normalizes separators so
/// model IDs across providers match consistently.
///
/// # Arguments
///
/// * `model_id` - Raw model identifier recorded on a message.
pub fn lookup_model_pricing(model_id: &str) -> Option<ModelPricing> {
    pricing_for_prompt(model_id, 0)
}

fn pricing_for_prompt(model_id: &str, prompt_tokens: u64) -> Option<ModelPricing> {
    let raw = model_id.trim().to_ascii_lowercase();
    if raw.is_empty() || raw == "unknown" {
        return None;
    }

    // Explicitly free or local-runtime models.
    if raw.ends_with(":free")
        || raw.starts_with("ollama/")
        || raw.starts_with("ollama:")
        || raw.starts_with("lmstudio/")
        || raw.starts_with("local/")
    {
        return Some(ModelPricing::new(0.0, 0.0, 0.0));
    }

    // Strip provider/region namespaces and variant tags like `:thinking`.
    let without_tag = raw.split(':').next().unwrap_or(&raw);
    let base = without_tag.rsplit('/').next().unwrap_or(without_tag);
    // Strip Bedrock region prefixes like `us.anthropic.claude-...`
    let normalized = base
        .trim_start_matches("us.")
        .trim_start_matches("eu.")
        .trim_start_matches("ap.")
        .trim_start_matches("global.")
        .trim_start_matches("anthropic.")
        .trim_start_matches("openai.")
        .trim_start_matches("google.")
        .trim_start_matches("meta.")
        .trim_start_matches("mistral.")
        .trim_start_matches("deepseek.")
        .trim_start_matches("amazon.");

    // Normalize dots and underscores to hyphens for version matching.
    let m = normalized.replace(['_', '.'], "-");

    // --- Anthropic Claude ---
    if m.contains("claude")
        || m.starts_with("opus")
        || m.starts_with("sonnet")
        || m.starts_with("haiku")
    {
        if m.contains("opus-4-5") || m.contains("opus-4-6") || m.contains("opus-4-7") {
            return Some(ModelPricing::new(5.0, 0.50, 25.0));
        }
        if m.contains("opus") {
            return Some(ModelPricing::new(15.0, 1.50, 75.0));
        }
        if m.contains("sonnet") {
            return Some(ModelPricing::new(3.0, 0.30, 15.0));
        }
        if m.contains("haiku-4-5") || m.contains("haiku-4") {
            return Some(ModelPricing::new(1.0, 0.10, 5.0));
        }
        if m.contains("3-5-haiku") || m.contains("haiku-3-5") {
            return Some(ModelPricing::new(0.80, 0.08, 4.0));
        }
        if m.contains("haiku") {
            return Some(ModelPricing::new(0.25, 0.03, 1.25));
        }
        return Some(ModelPricing::new(3.0, 0.30, 15.0));
    }

    // Standard text rates. Long-context pricing applies to the entire turn.
    // https://developers.openai.com/api/docs/pricing
    let gpt6 = match m.as_str() {
        "gpt-6-3-astra" | "gpt-6-2-astra" => Some(ModelPricing::new(8.0, 0.40, 40.0)),
        "gpt-6-2-sol" => Some(ModelPricing::new(2.0, 0.10, 10.0)),
        "gpt-6-1-sol" | "gpt-6-1-terra" => Some(ModelPricing::new(1.0, 0.05, 5.0)),
        "gpt-6-astra" => Some(ModelPricing::new(10.0, 1.0, 50.0)),
        "gpt-6-sol" => Some(ModelPricing::new(1.0, 0.10, 5.0)),
        "gpt-6-luna" => Some(ModelPricing::new(0.10, 0.01, 0.50)),
        _ => None,
    };
    if let Some(mut pricing) = gpt6 {
        if prompt_tokens > 272_000 {
            pricing.input_per_million *= 2.0;
            pricing.cached_input_per_million *= 2.0;
            pricing.output_per_million *= 1.5;
        }
        return Some(pricing);
    }

    // --- OpenAI GPT-5 / Codex ---
    if m.starts_with("gpt-5") || m.contains("codex") {
        if m.contains("nano") {
            return Some(ModelPricing::new(0.05, 0.005, 0.40));
        }
        if m.contains("mini") {
            return Some(ModelPricing::new(0.25, 0.025, 2.0));
        }
        if m.contains("pro") {
            return Some(ModelPricing::new(15.0, 1.50, 120.0));
        }
        if m.starts_with("gpt-5-2") || m.starts_with("gpt-5-3") || m.starts_with("gpt-5-4") {
            return Some(ModelPricing::new(1.75, 0.175, 14.0));
        }
        return Some(ModelPricing::new(1.25, 0.125, 10.0));
    }

    // --- OpenAI GPT-4 / o-series ---
    if m.starts_with("gpt-4-1") {
        if m.contains("nano") {
            return Some(ModelPricing::new(0.10, 0.025, 0.40));
        }
        if m.contains("mini") {
            return Some(ModelPricing::new(0.40, 0.10, 1.60));
        }
        return Some(ModelPricing::new(2.0, 0.50, 8.0));
    }
    if m.starts_with("gpt-4o") {
        if m.contains("mini") {
            return Some(ModelPricing::new(0.15, 0.075, 0.60));
        }
        return Some(ModelPricing::new(2.50, 1.25, 10.0));
    }
    if m.starts_with("gpt-4") {
        return Some(ModelPricing::new(10.0, 5.0, 30.0));
    }
    if m.starts_with("o4-mini") || m.starts_with("o3-mini") {
        return Some(ModelPricing::new(1.10, 0.275, 4.40));
    }
    if m.starts_with("o3-pro") {
        return Some(ModelPricing::new(20.0, 5.0, 80.0));
    }
    if m == "o3" || m.starts_with("o3-") {
        return Some(ModelPricing::new(2.0, 0.50, 8.0));
    }
    if m.starts_with("o1-pro") {
        return Some(ModelPricing::new(150.0, 75.0, 600.0));
    }
    if m.starts_with("o1-mini") {
        return Some(ModelPricing::new(1.10, 0.55, 4.40));
    }
    if m == "o1" || m.starts_with("o1-") {
        return Some(ModelPricing::new(15.0, 7.50, 60.0));
    }

    // --- Google Gemini ---
    if m.contains("gemini") {
        if m.contains("flash-lite") {
            return Some(ModelPricing::new(0.10, 0.025, 0.40));
        }
        if m.contains("3-pro") || m.contains("3-1-pro") || m.contains("2-5-pro") {
            return Some(ModelPricing::new(1.25, 0.3125, 10.0));
        }
        if m.contains("2-5-flash") || m.contains("3-flash") {
            return Some(ModelPricing::new(0.30, 0.075, 2.50));
        }
        if m.contains("2-0-flash") {
            return Some(ModelPricing::new(0.10, 0.025, 0.40));
        }
        if m.contains("1-5-pro") {
            return Some(ModelPricing::new(1.25, 0.3125, 5.0));
        }
        if m.contains("flash") {
            return Some(ModelPricing::new(0.15, 0.0375, 0.60));
        }
        return Some(ModelPricing::new(1.25, 0.3125, 10.0));
    }

    // --- xAI Grok ---
    if m.contains("grok") {
        if m.contains("fast") || m.contains("code") {
            return Some(ModelPricing::new(0.20, 0.05, 0.50));
        }
        if m.contains("mini") {
            return Some(ModelPricing::new(0.30, 0.075, 0.50));
        }
        return Some(ModelPricing::new(3.0, 0.75, 15.0));
    }

    // --- DeepSeek ---
    if m.contains("deepseek") {
        if m.contains("r1") || m.contains("reasoner") {
            return Some(ModelPricing::new(0.55, 0.14, 2.19));
        }
        return Some(ModelPricing::new(0.27, 0.07, 1.10));
    }

    // --- Moonshot Kimi ---
    if m.contains("kimi") {
        return Some(ModelPricing::new(0.60, 0.15, 2.50));
    }

    // --- Zhipu GLM ---
    if m.starts_with("glm-") || m.contains("-glm-") {
        return Some(ModelPricing::new(0.60, 0.11, 2.20));
    }

    // --- Qwen ---
    if m.contains("qwen") {
        if m.contains("max") || m.contains("plus") {
            return Some(ModelPricing::new(0.40, 0.10, 1.20));
        }
        return Some(ModelPricing::new(0.30, 0.075, 1.20));
    }

    // --- MiniMax ---
    if m.contains("minimax") {
        return Some(ModelPricing::new(0.30, 0.03, 1.20));
    }

    // --- Meta Llama ---
    if m.contains("llama") {
        return Some(ModelPricing::new(0.20, 0.05, 0.60));
    }

    // --- Mistral ---
    if m.contains("devstral") || m.contains("codestral") {
        return Some(ModelPricing::new(0.30, 0.075, 0.90));
    }
    if m.contains("mistral-large") {
        return Some(ModelPricing::new(2.0, 0.50, 6.0));
    }
    if m.contains("mistral") || m.contains("mixtral") {
        return Some(ModelPricing::new(0.30, 0.075, 0.90));
    }

    None
}

/// Usage metrics extracted from a single assistant turn within a conversation.
#[derive(Clone, Debug, Default, PartialEq, Setters, Serialize, Deserialize)]
#[setters(into, strip_option)]
pub struct TurnUsage {
    /// Model identifier associated with the turn, if recorded.
    pub model: Option<String>,
    /// Total prompt/input tokens including cached tokens.
    pub prompt_tokens: u64,
    /// Cache-read input tokens.
    pub cached_tokens: u64,
    /// Output/completion tokens generated.
    pub completion_tokens: u64,
    /// Exact USD cost reported by the provider API, if available.
    pub reported_cost: Option<f64>,
}

impl TurnUsage {
    /// Creates a `TurnUsage` from a domain `Usage` struct and optional model
    /// ID.
    ///
    /// # Arguments
    ///
    /// * `usage` - Token and optional cost metrics for a turn.
    /// * `model` - Optional model identifier string.
    pub fn from_usage(usage: &Usage, model: Option<String>) -> Self {
        Self {
            model,
            prompt_tokens: *usage.prompt_tokens as u64,
            cached_tokens: *usage.cached_tokens as u64,
            completion_tokens: *usage.completion_tokens as u64,
            reported_cost: usage.cost.filter(|c| c.is_finite() && *c >= 0.0),
        }
    }

    /// Resolves the USD cost, cost source, and estimated cache savings for this
    /// turn.
    pub fn resolve_cost(&self) -> (f64, CostSource, f64) {
        let pricing = self
            .model
            .as_deref()
            .and_then(|model| pricing_for_prompt(model, self.prompt_tokens));
        let cache_savings = pricing
            .map(|p| p.estimate_cache_savings(self.prompt_tokens, self.cached_tokens))
            .unwrap_or(0.0);

        if let Some(cost) = self.reported_cost {
            if cost > 0.0
                || pricing
                    .is_some_and(|p| p.input_per_million == 0.0 && p.output_per_million == 0.0)
            {
                return (cost, CostSource::Reported, cache_savings);
            }
            // If reported cost is 0.0 with zero tokens, treat as reported $0.
            if self.prompt_tokens == 0 && self.completion_tokens == 0 {
                return (0.0, CostSource::Reported, 0.0);
            }
        }

        if let Some(p) = pricing {
            let estimated = p.estimate_cost(
                self.prompt_tokens,
                self.cached_tokens,
                self.completion_tokens,
            );
            return (estimated, CostSource::Estimated, cache_savings);
        }

        if let Some(cost) = self.reported_cost {
            return (cost, CostSource::Reported, 0.0);
        }

        (0.0, CostSource::Unknown, 0.0)
    }

    /// Returns total tokens (prompt + completion) for this turn.
    pub fn total_tokens(&self) -> u64 {
        self.prompt_tokens.saturating_add(self.completion_tokens)
    }
}

/// Lightweight usage summary for a single persisted conversation.
#[derive(Clone, Debug, PartialEq, Setters, Serialize, Deserialize)]
#[setters(into, strip_option)]
pub struct ConversationUsageRecord {
    /// Unique conversation identifier.
    pub id: ConversationId,
    /// Optional conversation title.
    pub title: Option<String>,
    /// Creation timestamp of the conversation.
    pub created_at: DateTime<Utc>,
    /// Effective activity timestamp (`updated_at` when present, otherwise
    /// `created_at`).
    pub timestamp: DateTime<Utc>,
    /// Extracted per-turn usage entries from the conversation context.
    pub turns: Vec<TurnUsage>,
}

impl ConversationUsageRecord {
    /// Creates a new `ConversationUsageRecord`.
    ///
    /// # Arguments
    ///
    /// * `id` - Conversation identifier.
    /// * `created_at` - Conversation creation timestamp.
    /// * `timestamp` - Effective activity timestamp.
    pub fn new(id: ConversationId, created_at: DateTime<Utc>, timestamp: DateTime<Utc>) -> Self {
        Self { id, title: None, created_at, timestamp, turns: Vec::new() }
    }

    /// Extracts a `ConversationUsageRecord` from persisted conversation fields
    /// and an optional deserialized `Context`.
    ///
    /// # Arguments
    ///
    /// * `id` - Conversation identifier.
    /// * `title` - Optional conversation title.
    /// * `created_at` - Creation timestamp.
    /// * `updated_at` - Optional last update timestamp.
    /// * `context` - Optional conversation context containing message entries.
    pub fn from_context(
        id: ConversationId,
        title: Option<String>,
        created_at: DateTime<Utc>,
        updated_at: Option<DateTime<Utc>>,
        context: Option<&Context>,
    ) -> Self {
        let timestamp = updated_at.unwrap_or(created_at);
        let mut turns = Vec::new();
        let mut fallback_model: Option<String> = None;

        if let Some(ctx) = context {
            // Find the latest explicit model in the conversation to attribute
            // any compacted summary entries that lack an explicit model field.
            for entry in &ctx.messages {
                if let ContextMessage::Text(text) = &entry.message
                    && let Some(model) = &text.model
                {
                    fallback_model = Some(model.as_str().to_string());
                }
            }

            for entry in &ctx.messages {
                if let Some(usage) = &entry.usage {
                    let has_activity = *usage.prompt_tokens > 0
                        || *usage.completion_tokens > 0
                        || *usage.total_tokens > 0
                        || usage.cost.is_some_and(|c| c > 0.0);
                    if !has_activity {
                        continue;
                    }
                    let model = match &entry.message {
                        ContextMessage::Text(text) => text
                            .model
                            .as_ref()
                            .map(|m| m.as_str().to_string())
                            .or_else(|| fallback_model.clone()),
                        _ => fallback_model.clone(),
                    };
                    turns.push(TurnUsage::from_usage(usage, model));
                }
            }
        }

        Self { id, title, created_at, timestamp, turns }
    }
}

/// Aggregated spend and token metrics for a single time window.
#[derive(Clone, Debug, Default, PartialEq, Setters, Serialize, Deserialize)]
#[setters(into, strip_option)]
pub struct WindowSummary {
    /// Time window this summary represents.
    pub period: CostPeriod,
    /// Display label for the window (e.g. `This Month (Dec 2026)`).
    pub label: String,
    /// Total estimated + reported USD spend in the window.
    pub total_cost: f64,
    /// Portion of `total_cost` backed by API-reported exact costs.
    pub reported_cost: f64,
    /// Portion of `total_cost` estimated via the built-in pricing catalog.
    pub estimated_cost: f64,
    /// Average daily USD spend over the elapsed days of the window.
    pub daily_avg_cost: f64,
    /// Total prompt/input tokens (including cached tokens).
    pub prompt_tokens: u64,
    /// Total cache-read tokens.
    pub cached_tokens: u64,
    /// Total output/completion tokens.
    pub completion_tokens: u64,
    /// Total tokens (`prompt_tokens + completion_tokens`).
    pub total_tokens: u64,
    /// Percentage of prompt tokens served from cache (`0.0..=100.0`).
    pub cache_hit_rate: f64,
    /// Estimated USD saved from prompt cache hits.
    pub cache_savings: f64,
    /// Number of distinct conversations with recorded usage in this window.
    pub sessions: usize,
    /// Number of assistant turns with recorded usage in this window.
    pub turns: usize,
    /// Number of turns whose model lacked pricing and API-reported cost.
    pub unpriced_turns: usize,
    /// Aggregate cost determination source for this window.
    pub cost_source: CostSource,
    /// Spend in the immediately preceding comparison window, if available.
    pub prior_period_cost: Option<f64>,
    /// Percentage change compared to the immediately preceding window.
    pub delta_percent: Option<f64>,
}

/// Spend and token breakdown for a single model within the focused window.
#[derive(Clone, Debug, Default, PartialEq, Setters, Serialize, Deserialize)]
#[setters(into, strip_option)]
pub struct ModelCostBreakdown {
    /// Model identifier (or `"unknown"` when absent).
    pub model: String,
    /// Total USD spend attributed to this model.
    pub total_cost: f64,
    /// Share of focused window spend (`0.0..=100.0`).
    pub share_percent: f64,
    /// Total prompt/input tokens.
    pub prompt_tokens: u64,
    /// Total cache-read tokens.
    pub cached_tokens: u64,
    /// Total output/completion tokens.
    pub completion_tokens: u64,
    /// Number of distinct sessions using this model.
    pub sessions: usize,
    /// Number of turns attributed to this model.
    pub turns: usize,
    /// Aggregate cost source for this model.
    pub cost_source: CostSource,
    /// Estimated USD saved from cache hits on this model.
    pub cache_savings: f64,
}

/// Single day bucket in a daily spend trend series.
#[derive(Clone, Debug, Default, PartialEq, Setters, Serialize, Deserialize)]
#[setters(into, strip_option)]
pub struct DailySpendPoint {
    /// ISO calendar date in local time (`YYYY-MM-DD`).
    pub date: String,
    /// Short human-readable label (e.g. `Dec 07`).
    pub label: String,
    /// Total USD spend on this day.
    pub cost: f64,
    /// Total tokens consumed on this day.
    pub tokens: u64,
    /// Distinct conversations active on this day.
    pub sessions: usize,
    /// Total usage turns on this day.
    pub turns: usize,
}

/// Cost summary for a single conversation session.
#[derive(Clone, Debug, PartialEq, Setters, Serialize, Deserialize)]
#[setters(into, strip_option)]
pub struct SessionCostSummary {
    /// Conversation identifier.
    pub id: ConversationId,
    /// Display title (falls back to short conversation ID when untitled).
    pub title: String,
    /// Effective activity timestamp.
    pub timestamp: DateTime<Utc>,
    /// Model accounting for the largest share of turns/spend in this session.
    pub primary_model: String,
    /// Total USD spend for this session.
    pub total_cost: f64,
    /// Total prompt/input tokens.
    pub prompt_tokens: u64,
    /// Total cache-read tokens.
    pub cached_tokens: u64,
    /// Total output/completion tokens.
    pub completion_tokens: u64,
    /// Number of usage turns in this session.
    pub turns: usize,
    /// Cost source classification for this session.
    pub cost_source: CostSource,
}

/// End-of-month spend projection based on current calendar month pace.
#[derive(Clone, Debug, Default, PartialEq, Setters, Serialize, Deserialize)]
#[setters(into, strip_option)]
pub struct MonthlyProjection {
    /// Human-readable month label (e.g. `Dec 2026`).
    pub month_label: String,
    /// Number of calendar days elapsed in the current month (at least 1).
    pub days_elapsed: u32,
    /// Total calendar days in the current month.
    pub days_in_month: u32,
    /// Spend accumulated so far in the current calendar month.
    pub month_to_date_cost: f64,
    /// Current average daily burn rate in USD.
    pub daily_pace: f64,
    /// Projected total USD spend for the full month at the current pace.
    pub projected_month_total: f64,
}

/// Complete spend report produced by aggregating conversation usage history.
#[derive(Clone, Debug, PartialEq, Setters, Serialize, Deserialize)]
#[setters(into, strip_option)]
pub struct CostReport {
    /// UTC timestamp when the report was generated.
    pub generated_at: DateTime<Utc>,
    /// Period selected for detailed breakdowns (daily chart, models, sessions).
    pub focused_period: CostPeriod,
    /// True when filtered to the current workspace only; false for all
    /// workspaces.
    pub workspace_scoped: bool,
    /// Summary rows for all standard periods (24h, 7d, 30d, 90d, Month, plus
    /// All Time when focused).
    pub windows: Vec<WindowSummary>,
    /// Detailed summary for `focused_period`.
    pub focused: WindowSummary,
    /// Calendar month projection derived from current-month pace.
    pub projection: MonthlyProjection,
    /// Chronological daily spend buckets for the focused period.
    pub daily_series: Vec<DailySpendPoint>,
    /// Per-model cost breakdown for the focused period, sorted by cost
    /// descending.
    pub by_model: Vec<ModelCostBreakdown>,
    /// Top most expensive sessions in the focused period, sorted by cost
    /// descending.
    pub top_sessions: Vec<SessionCostSummary>,
}

impl CostReport {
    /// Builds a comprehensive `CostReport` from conversation usage records.
    ///
    /// # Arguments
    ///
    /// * `records` - Conversation usage records loaded from persistence.
    /// * `now` - Reference UTC timestamp for window boundaries.
    /// * `tz_offset_secs` - Local timezone offset in seconds east of UTC.
    /// * `focused_period` - Time window to highlight in detailed breakdowns.
    /// * `workspace_scoped` - Whether records were filtered to the current
    ///   workspace.
    pub fn build(
        records: &[ConversationUsageRecord],
        now: DateTime<Utc>,
        tz_offset_secs: i32,
        focused_period: CostPeriod,
        workspace_scoped: bool,
    ) -> Self {
        let offset = FixedOffset::east_opt(tz_offset_secs)
            .unwrap_or_else(|| FixedOffset::east_opt(0).expect("UTC offset 0 is always valid"));
        let now_local = now.with_timezone(&offset);
        let month_label = now_local.format("%b %Y").to_string();

        // Compute summaries for the 5 standard windows.
        let mut windows = Vec::with_capacity(6);
        for period in CostPeriod::standard_windows() {
            windows.push(aggregate_window(
                records,
                period,
                now,
                tz_offset_secs,
                &month_label,
            ));
        }

        // Include AllTime row if the user explicitly focused on AllTime.
        let focused = if focused_period == CostPeriod::AllTime {
            let all_summary = aggregate_window(
                records,
                CostPeriod::AllTime,
                now,
                tz_offset_secs,
                &month_label,
            );
            windows.push(all_summary.clone());
            all_summary
        } else {
            windows
                .iter()
                .find(|w| w.period == focused_period)
                .cloned()
                .unwrap_or_else(|| {
                    aggregate_window(records, focused_period, now, tz_offset_secs, &month_label)
                })
        };

        // Compute calendar month projection from CurrentMonth summary.
        let month_summary = windows
            .iter()
            .find(|w| w.period == CostPeriod::CurrentMonth)
            .cloned()
            .unwrap_or_default();
        let days_in_month = days_in_calendar_month(now_local.year(), now_local.month());
        let days_elapsed = now_local.day().max(1);
        let daily_pace = month_summary.total_cost / (days_elapsed as f64);
        let projected_month_total = daily_pace * (days_in_month as f64);
        let projection = MonthlyProjection {
            month_label,
            days_elapsed,
            days_in_month,
            month_to_date_cost: month_summary.total_cost,
            daily_pace,
            projected_month_total,
        };

        // Filter records belonging to the focused period for detailed views.
        let focused_start = focused_period.start_utc(now, tz_offset_secs);
        let focused_records: Vec<&ConversationUsageRecord> = records
            .iter()
            .filter(|r| !r.turns.is_empty())
            .filter(|r| focused_start.is_none_or(|start| r.timestamp >= start))
            .filter(|r| r.timestamp <= now + Duration::minutes(5))
            .collect();

        let by_model = build_model_breakdown(&focused_records, focused.total_cost);
        let top_sessions = build_top_sessions(&focused_records, 5);
        let daily_series = build_daily_series(&focused_records, focused_period, now, offset);

        Self {
            generated_at: now,
            focused_period,
            workspace_scoped,
            windows,
            focused,
            projection,
            daily_series,
            by_model,
            top_sessions,
        }
    }

    /// Builds a `CostReport` for every supported period (`24h`, `7d`, `30d`,
    /// `90d`, `month`, `all`) from a single loaded record slice so interactive
    /// views can switch windows instantaneously.
    ///
    /// # Arguments
    ///
    /// * `records` - Conversation usage records loaded from persistence.
    /// * `now` - Reference UTC timestamp for window boundaries.
    /// * `tz_offset_secs` - Local timezone offset in seconds east of UTC.
    /// * `workspace_scoped` - Whether records were filtered to the current
    ///   workspace.
    pub fn build_all(
        records: &[ConversationUsageRecord],
        now: DateTime<Utc>,
        tz_offset_secs: i32,
        workspace_scoped: bool,
    ) -> Vec<Self> {
        CostPeriod::all_windows()
            .into_iter()
            .map(|period| Self::build(records, now, tz_offset_secs, period, workspace_scoped))
            .collect()
    }
}

fn aggregate_window(
    records: &[ConversationUsageRecord],
    period: CostPeriod,
    now: DateTime<Utc>,
    tz_offset_secs: i32,
    month_label: &str,
) -> WindowSummary {
    let start = period.start_utc(now, tz_offset_secs);
    let label = match period {
        CostPeriod::CurrentMonth => format!("This Month ({month_label})"),
        _ => period.label().to_string(),
    };

    let mut total_cost = 0.0;
    let mut reported_cost = 0.0;
    let mut estimated_cost = 0.0;
    let mut prompt_tokens = 0u64;
    let mut cached_tokens = 0u64;
    let mut completion_tokens = 0u64;
    let mut cache_savings = 0.0;
    let mut sessions = 0usize;
    let mut turns = 0usize;
    let mut unpriced_turns = 0usize;
    let mut cost_source = CostSource::Unknown;
    let mut earliest_ts: Option<DateTime<Utc>> = None;

    for record in records {
        if record.turns.is_empty() {
            continue;
        }
        if start.is_some_and(|s| record.timestamp < s) {
            continue;
        }
        if record.timestamp > now + Duration::minutes(5) {
            continue;
        }

        sessions += 1;
        earliest_ts = Some(match earliest_ts {
            Some(prev) => prev.min(record.timestamp),
            None => record.timestamp,
        });

        for turn in &record.turns {
            let (turn_cost, source, savings) = turn.resolve_cost();
            total_cost += turn_cost;
            match source {
                CostSource::Reported => reported_cost += turn_cost,
                CostSource::Estimated => estimated_cost += turn_cost,
                CostSource::Mixed => estimated_cost += turn_cost,
                CostSource::Unknown => unpriced_turns += 1,
            }
            cost_source = cost_source.combine(source);
            prompt_tokens = prompt_tokens.saturating_add(turn.prompt_tokens);
            cached_tokens =
                cached_tokens.saturating_add(turn.cached_tokens.min(turn.prompt_tokens));
            completion_tokens = completion_tokens.saturating_add(turn.completion_tokens);
            cache_savings += savings;
            turns += 1;
        }
    }

    let total_tokens = prompt_tokens.saturating_add(completion_tokens);
    let cache_hit_rate = if prompt_tokens > 0 {
        (cached_tokens as f64 / prompt_tokens as f64) * 100.0
    } else {
        0.0
    };

    let offset = FixedOffset::east_opt(tz_offset_secs)
        .unwrap_or_else(|| FixedOffset::east_opt(0).expect("UTC offset 0 is always valid"));
    let now_local = now.with_timezone(&offset);
    let elapsed_days = match period {
        CostPeriod::Last24Hours => 1.0,
        CostPeriod::Last7Days => 7.0,
        CostPeriod::Last30Days => 30.0,
        CostPeriod::Last90Days => 90.0,
        CostPeriod::CurrentMonth => now_local.day().max(1) as f64,
        CostPeriod::AllTime => earliest_ts
            .map(|first| {
                let secs = now.signed_duration_since(first).num_seconds().max(86_400);
                (secs as f64 / 86_400.0).max(1.0)
            })
            .unwrap_or(1.0),
    };
    let daily_avg_cost = total_cost / elapsed_days;

    // Prior period comparison for trend delta.
    let (prior_period_cost, delta_percent) =
        if let Some((prior_start, prior_end)) = period.prior_bounds(now, tz_offset_secs) {
            let mut prior_cost = 0.0;
            let mut has_prior_sessions = false;
            for record in records {
                if record.turns.is_empty() {
                    continue;
                }
                if record.timestamp >= prior_start && record.timestamp < prior_end {
                    has_prior_sessions = true;
                    for turn in &record.turns {
                        let (c, _, _) = turn.resolve_cost();
                        prior_cost += c;
                    }
                }
            }
            if has_prior_sessions && prior_cost > 0.0001 {
                let delta = ((total_cost - prior_cost) / prior_cost) * 100.0;
                (Some(prior_cost), Some(delta))
            } else {
                (None, None)
            }
        } else {
            (None, None)
        };

    WindowSummary {
        period,
        label,
        total_cost,
        reported_cost,
        estimated_cost,
        daily_avg_cost,
        prompt_tokens,
        cached_tokens,
        completion_tokens,
        total_tokens,
        cache_hit_rate,
        cache_savings,
        sessions,
        turns,
        unpriced_turns,
        cost_source,
        prior_period_cost,
        delta_percent,
    }
}

fn build_model_breakdown(
    records: &[&ConversationUsageRecord],
    total_window_cost: f64,
) -> Vec<ModelCostBreakdown> {
    struct Acc {
        total_cost: f64,
        prompt_tokens: u64,
        cached_tokens: u64,
        completion_tokens: u64,
        sessions: HashSet<ConversationId>,
        turns: usize,
        cost_source: CostSource,
        cache_savings: f64,
    }

    let mut by_model: HashMap<String, Acc> = HashMap::new();

    for record in records {
        for turn in &record.turns {
            let model_key = turn
                .model
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("unknown")
                .to_string();
            let (turn_cost, source, savings) = turn.resolve_cost();

            let entry = by_model.entry(model_key).or_insert_with(|| Acc {
                total_cost: 0.0,
                prompt_tokens: 0,
                cached_tokens: 0,
                completion_tokens: 0,
                sessions: HashSet::new(),
                turns: 0,
                cost_source: CostSource::Unknown,
                cache_savings: 0.0,
            });
            entry.total_cost += turn_cost;
            entry.prompt_tokens = entry.prompt_tokens.saturating_add(turn.prompt_tokens);
            entry.cached_tokens = entry
                .cached_tokens
                .saturating_add(turn.cached_tokens.min(turn.prompt_tokens));
            entry.completion_tokens = entry
                .completion_tokens
                .saturating_add(turn.completion_tokens);
            entry.sessions.insert(record.id);
            entry.turns += 1;
            entry.cost_source = entry.cost_source.combine(source);
            entry.cache_savings += savings;
        }
    }

    let mut rows: Vec<ModelCostBreakdown> = by_model
        .into_iter()
        .map(|(model, acc)| {
            let share_percent = if total_window_cost > 0.0 {
                (acc.total_cost / total_window_cost) * 100.0
            } else {
                0.0
            };
            ModelCostBreakdown {
                model,
                total_cost: acc.total_cost,
                share_percent,
                prompt_tokens: acc.prompt_tokens,
                cached_tokens: acc.cached_tokens,
                completion_tokens: acc.completion_tokens,
                sessions: acc.sessions.len(),
                turns: acc.turns,
                cost_source: acc.cost_source,
                cache_savings: acc.cache_savings,
            }
        })
        .collect();

    rows.sort_by(|a, b| {
        b.total_cost
            .total_cmp(&a.total_cost)
            .then_with(|| b.turns.cmp(&a.turns))
            .then_with(|| a.model.cmp(&b.model))
    });

    rows
}

fn build_top_sessions(
    records: &[&ConversationUsageRecord],
    limit: usize,
) -> Vec<SessionCostSummary> {
    let mut sessions: Vec<SessionCostSummary> = records
        .iter()
        .map(|record| {
            let mut total_cost = 0.0;
            let mut prompt_tokens = 0u64;
            let mut cached_tokens = 0u64;
            let mut completion_tokens = 0u64;
            let mut cost_source = CostSource::Unknown;
            let mut model_weights: HashMap<&str, (f64, usize)> = HashMap::new();

            for turn in &record.turns {
                let (turn_cost, source, _) = turn.resolve_cost();
                total_cost += turn_cost;
                prompt_tokens = prompt_tokens.saturating_add(turn.prompt_tokens);
                cached_tokens =
                    cached_tokens.saturating_add(turn.cached_tokens.min(turn.prompt_tokens));
                completion_tokens = completion_tokens.saturating_add(turn.completion_tokens);
                cost_source = cost_source.combine(source);

                let model_name = turn
                    .model
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("unknown");
                let weight = model_weights.entry(model_name).or_insert((0.0, 0));
                weight.0 += turn_cost;
                weight.1 += 1;
            }

            let primary_model = model_weights
                .into_iter()
                .max_by(|a, b| {
                    a.1.0
                        .total_cmp(&b.1.0)
                        .then_with(|| a.1.1.cmp(&b.1.1))
                        .then_with(|| b.0.cmp(a.0))
                })
                .map(|(m, _)| m.to_string())
                .unwrap_or_else(|| "unknown".to_string());

            let title = record
                .title
                .as_deref()
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(ToString::to_string)
                .unwrap_or_else(|| {
                    let short_id: String = record.id.to_string().chars().take(8).collect();
                    format!("Session {short_id}")
                });

            SessionCostSummary {
                id: record.id,
                title,
                timestamp: record.timestamp,
                primary_model,
                total_cost,
                prompt_tokens,
                cached_tokens,
                completion_tokens,
                turns: record.turns.len(),
                cost_source,
            }
        })
        .collect();

    sessions.sort_by(|a, b| {
        b.total_cost
            .total_cmp(&a.total_cost)
            .then_with(|| b.timestamp.cmp(&a.timestamp))
    });
    sessions.truncate(limit);
    sessions
}

fn build_daily_series(
    records: &[&ConversationUsageRecord],
    period: CostPeriod,
    now: DateTime<Utc>,
    offset: FixedOffset,
) -> Vec<DailySpendPoint> {
    let today_local = now.with_timezone(&offset).date_naive();
    let num_days: i64 = match period {
        CostPeriod::Last24Hours => 2,
        CostPeriod::Last7Days => 7,
        CostPeriod::Last30Days => 30,
        CostPeriod::Last90Days => 90,
        CostPeriod::CurrentMonth => today_local.day() as i64,
        CostPeriod::AllTime => {
            let earliest = records
                .iter()
                .map(|r| r.timestamp.with_timezone(&offset).date_naive())
                .min()
                .unwrap_or(today_local);
            let span = (today_local - earliest).num_days() + 1;
            span.clamp(1, 90)
        }
    };

    let start_date = today_local - Duration::days(num_days.saturating_sub(1));

    struct DayAcc {
        cost: f64,
        tokens: u64,
        sessions: HashSet<ConversationId>,
        turns: usize,
    }

    let mut buckets: BTreeMap<NaiveDate, DayAcc> = BTreeMap::new();
    for offset_day in 0..num_days {
        let date = start_date + Duration::days(offset_day);
        buckets.insert(
            date,
            DayAcc { cost: 0.0, tokens: 0, sessions: HashSet::new(), turns: 0 },
        );
    }

    for record in records {
        let local_date = record.timestamp.with_timezone(&offset).date_naive();
        if let Some(bucket) = buckets.get_mut(&local_date) {
            bucket.sessions.insert(record.id);
            for turn in &record.turns {
                let (turn_cost, _, _) = turn.resolve_cost();
                bucket.cost += turn_cost;
                bucket.tokens = bucket.tokens.saturating_add(turn.total_tokens());
                bucket.turns += 1;
            }
        }
    }

    buckets
        .into_iter()
        .map(|(date, acc)| DailySpendPoint {
            date: date.format("%Y-%m-%d").to_string(),
            label: date.format("%b %d").to_string(),
            cost: acc.cost,
            tokens: acc.tokens,
            sessions: acc.sessions.len(),
            turns: acc.turns,
        })
        .collect()
}

fn month_start_utc(now: DateTime<Utc>, tz_offset_secs: i32) -> DateTime<Utc> {
    let offset = FixedOffset::east_opt(tz_offset_secs)
        .unwrap_or_else(|| FixedOffset::east_opt(0).expect("UTC offset 0 is always valid"));
    let local = now.with_timezone(&offset);
    let naive_start = NaiveDate::from_ymd_opt(local.year(), local.month(), 1)
        .expect("Day 1 of any valid year/month always exists")
        .and_hms_opt(0, 0, 0)
        .expect("00:00:00 is always valid");
    offset
        .from_local_datetime(&naive_start)
        .single()
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(|| Utc.from_utc_datetime(&naive_start))
}

fn prev_month_start_utc(now: DateTime<Utc>, tz_offset_secs: i32) -> DateTime<Utc> {
    let offset = FixedOffset::east_opt(tz_offset_secs)
        .unwrap_or_else(|| FixedOffset::east_opt(0).expect("UTC offset 0 is always valid"));
    let local = now.with_timezone(&offset);
    let (prev_year, prev_month) = if local.month() == 1 {
        (local.year() - 1, 12)
    } else {
        (local.year(), local.month() - 1)
    };
    let naive_start = NaiveDate::from_ymd_opt(prev_year, prev_month, 1)
        .expect("Day 1 of any valid year/month always exists")
        .and_hms_opt(0, 0, 0)
        .expect("00:00:00 is always valid");
    offset
        .from_local_datetime(&naive_start)
        .single()
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(|| Utc.from_utc_datetime(&naive_start))
}

fn days_in_calendar_month(year: i32, month: u32) -> u32 {
    let (next_year, next_month) = if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    let start = NaiveDate::from_ymd_opt(year, month, 1).expect("Valid month start");
    let next = NaiveDate::from_ymd_opt(next_year, next_month, 1).expect("Valid next month start");
    (next - start).num_days().max(1) as u32
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::{ContextMessage, ModelId, Role, TextMessage, TokenCount};

    fn fixture_now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 15, 12, 0, 0).unwrap()
    }

    fn fixture_record(
        hours_ago: i64,
        title: Option<&str>,
        turns: Vec<TurnUsage>,
    ) -> ConversationUsageRecord {
        let ts = fixture_now() - Duration::hours(hours_ago);
        let mut record = ConversationUsageRecord::new(ConversationId::generate(), ts, ts);
        if let Some(t) = title {
            record = record.title(t);
        }
        record.turns(turns)
    }

    #[test]
    fn test_cost_period_parse_aliases() {
        let cases = [
            ("24h", Some(CostPeriod::Last24Hours)),
            ("24hr", Some(CostPeriod::Last24Hours)),
            ("today", Some(CostPeriod::Last24Hours)),
            ("7d", Some(CostPeriod::Last7Days)),
            ("week", Some(CostPeriod::Last7Days)),
            ("30d", Some(CostPeriod::Last30Days)),
            ("90d", Some(CostPeriod::Last90Days)),
            ("quarter", Some(CostPeriod::Last90Days)),
            ("month", Some(CostPeriod::CurrentMonth)),
            ("MTD", Some(CostPeriod::CurrentMonth)),
            ("all", Some(CostPeriod::AllTime)),
            ("invalid", None),
        ];

        for (input, expected) in cases {
            let actual = CostPeriod::parse(input);
            assert_eq!(actual, expected);
        }
    }

    #[test]
    fn test_astra_long_context_rates() {
        let fixture = "openai/gpt-6.3-astra";
        let actual = [272_000, 272_001].map(|tokens| pricing_for_prompt(fixture, tokens).unwrap());
        let expected = [
            ModelPricing::new(8.0, 0.40, 40.0),
            ModelPricing::new(16.0, 0.80, 60.0),
        ];
        assert_eq!(actual, expected);
    }

    #[test]
    fn test_lookup_model_pricing_normalizes_providers() {
        let claude_sonnet = lookup_model_pricing("anthropic/claude-sonnet-4-5-20250929")
            .expect("Claude Sonnet should have pricing");
        assert_eq!(claude_sonnet, ModelPricing::new(3.0, 0.30, 15.0));

        let bedrock_opus = lookup_model_pricing("us.anthropic.claude-opus-4-6-v1:0")
            .expect("Bedrock Claude Opus 4.6 should have pricing");
        assert_eq!(bedrock_opus, ModelPricing::new(5.0, 0.50, 25.0));

        let codex = lookup_model_pricing("openai/gpt-5.3-codex")
            .expect("GPT-5.3 Codex should have pricing");
        assert_eq!(codex, ModelPricing::new(1.75, 0.175, 14.0));

        let free_model = lookup_model_pricing("qwen/qwen3-coder:free")
            .expect("Free model should resolve to zero pricing");
        assert_eq!(free_model, ModelPricing::new(0.0, 0.0, 0.0));

        let unknown = lookup_model_pricing("totally-custom-internal-model");
        assert_eq!(unknown, None);
    }

    #[test]
    fn test_model_pricing_estimate_cost_and_cache_savings() {
        let pricing = ModelPricing::new(3.0, 0.30, 15.0);
        // 1,000,000 prompt tokens of which 800,000 are cached + 100,000
        // completion tokens Uncached input: 200K * $3/1M = $0.60
        // Cached input:   800K * $0.30/1M = $0.24
        // Output:         100K * $15/1M = $1.50
        // Total = $2.34
        let actual_cost = pricing.estimate_cost(1_000_000, 800_000, 100_000);
        assert!((actual_cost - 2.34).abs() < 1e-9);

        // Cache savings: 800K * ($3.00 - $0.30)/1M = $2.16
        let actual_savings = pricing.estimate_cache_savings(1_000_000, 800_000);
        assert!((actual_savings - 2.16).abs() < 1e-9);
    }

    #[test]
    fn test_turn_usage_prefers_reported_cost_when_present() {
        let fixture = TurnUsage::default()
            .model("anthropic/claude-sonnet-4")
            .prompt_tokens(1_000_000u64)
            .cached_tokens(500_000u64)
            .completion_tokens(100_000u64)
            .reported_cost(4.25);

        let (cost, source, savings) = fixture.resolve_cost();
        assert!((cost - 4.25).abs() < 1e-9);
        assert_eq!(source, CostSource::Reported);
        assert!((savings - 1.35).abs() < 1e-9);
    }

    #[test]
    fn test_cost_report_aggregates_all_five_windows() {
        let records = vec![
            // 2 hours ago (inside 24h, 7d, 30d, 90d, current month Dec 2026) ->
            // $1.00 reported
            fixture_record(
                2,
                Some("Recent fix"),
                vec![
                    TurnUsage::default()
                        .model("anthropic/claude-sonnet-4")
                        .prompt_tokens(100_000u64)
                        .cached_tokens(50_000u64)
                        .completion_tokens(10_000u64)
                        .reported_cost(1.0),
                ],
            ),
            // 3 days ago (inside 7d, 30d, 90d, current month Dec 2026) -> $2.00
            // reported
            fixture_record(
                72,
                Some("Refactor auth"),
                vec![
                    TurnUsage::default()
                        .model("openai/gpt-5.3-codex")
                        .prompt_tokens(200_000u64)
                        .cached_tokens(100_000u64)
                        .completion_tokens(20_000u64)
                        .reported_cost(2.0),
                ],
            ),
            // 20 days ago (Nov 25 -> inside 30d & 90d, NOT current month Dec
            // 2026) -> $4.00
            fixture_record(
                20 * 24,
                Some("November work"),
                vec![
                    TurnUsage::default()
                        .model("anthropic/claude-opus-4-6")
                        .prompt_tokens(300_000u64)
                        .cached_tokens(0u64)
                        .completion_tokens(30_000u64)
                        .reported_cost(4.0),
                ],
            ),
            // 60 days ago (inside 90d only) -> $8.00
            fixture_record(
                60 * 24,
                Some("October work"),
                vec![
                    TurnUsage::default()
                        .model("anthropic/claude-sonnet-4")
                        .prompt_tokens(400_000u64)
                        .cached_tokens(0u64)
                        .completion_tokens(40_000u64)
                        .reported_cost(8.0),
                ],
            ),
        ];

        let actual = CostReport::build(&records, fixture_now(), 0, CostPeriod::Last30Days, false);

        assert_eq!(actual.windows.len(), 5);
        let cost_for = |p: CostPeriod| {
            actual
                .windows
                .iter()
                .find(|w| w.period == p)
                .expect("window should exist")
                .total_cost
        };

        assert!((cost_for(CostPeriod::Last24Hours) - 1.0).abs() < 1e-9);
        assert!((cost_for(CostPeriod::Last7Days) - 3.0).abs() < 1e-9);
        assert!((cost_for(CostPeriod::Last30Days) - 7.0).abs() < 1e-9);
        assert!((cost_for(CostPeriod::Last90Days) - 15.0).abs() < 1e-9);
        assert!((cost_for(CostPeriod::CurrentMonth) - 3.0).abs() < 1e-9);

        // Projection: $3.00 over 15 days of Dec (31 days) -> $0.20/day -> $6.20
        // projected
        assert_eq!(actual.projection.days_elapsed, 15);
        assert_eq!(actual.projection.days_in_month, 31);
        assert!((actual.projection.projected_month_total - 6.2).abs() < 1e-9);

        // Focused on 30d -> 3 models sorted by cost descending: opus ($4),
        // codex ($2), sonnet ($1)
        assert_eq!(actual.by_model.len(), 3);
        assert_eq!(actual.by_model[0].model, "anthropic/claude-opus-4-6");
        assert_eq!(actual.by_model[1].model, "openai/gpt-5.3-codex");
        assert_eq!(actual.by_model[2].model, "anthropic/claude-sonnet-4");

        // Top sessions in 30d -> November work ($4), Refactor auth ($2), Recent
        // fix ($1)
        assert_eq!(actual.top_sessions.len(), 3);
        assert_eq!(actual.top_sessions[0].title, "November work");
    }

    #[test]
    fn test_conversation_usage_record_from_context_attributes_compacted_turns() {
        let mut context = Context::default();
        // Simulated compacted summary message with usage but no model field
        context = context.add_entry(
            crate::MessageEntry::from(ContextMessage::Text(TextMessage::new(
                Role::User,
                "Compacted summary",
            )))
            .usage(Usage {
                prompt_tokens: TokenCount::Actual(50_000),
                completion_tokens: TokenCount::Actual(5_000),
                total_tokens: TokenCount::Actual(55_000),
                cached_tokens: TokenCount::Actual(10_000),
                cost: None,
            }),
        );
        // Subsequent assistant message with explicit model
        context = context.add_entry(
            crate::MessageEntry::from(ContextMessage::Text(
                TextMessage::new(Role::Assistant, "Done")
                    .model(ModelId::new("anthropic/claude-sonnet-4")),
            ))
            .usage(Usage {
                prompt_tokens: TokenCount::Actual(20_000),
                completion_tokens: TokenCount::Actual(2_000),
                total_tokens: TokenCount::Actual(22_000),
                cached_tokens: TokenCount::Actual(5_000),
                cost: None,
            }),
        );

        let now = fixture_now();
        let actual = ConversationUsageRecord::from_context(
            ConversationId::generate(),
            Some("Test".to_string()),
            now,
            None,
            Some(&context),
        );

        assert_eq!(actual.turns.len(), 2);
        assert_eq!(
            actual.turns[0].model.as_deref(),
            Some("anthropic/claude-sonnet-4")
        );
        assert_eq!(
            actual.turns[1].model.as_deref(),
            Some("anthropic/claude-sonnet-4")
        );
    }
}

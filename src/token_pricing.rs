//! Reference prices for CatDesk's API-equivalent estimate, not an API bill.
//!
//! OpenAI Standard text rates, short context, uncached (USD per 1M tokens).
//! Verified 2026-12-06: https://developers.openai.com/api/docs/pricing

pub(crate) const LEGACY_USAGE_BUCKET: &str = "through-gpt-5.6";
pub(crate) const UNPRICED_USAGE_BUCKET: &str = "unpriced";

#[derive(Debug, Clone, Copy)]
pub(crate) struct ModelRate {
    pub(crate) model_id: &'static str,
    input_usd_per_million: f64,
    output_usd_per_million: f64,
}

impl ModelRate {
    const fn new(model_id: &'static str, input: f64, output: f64) -> Self {
        Self {
            model_id,
            input_usd_per_million: input,
            output_usd_per_million: output,
        }
    }
}

const MODEL_RATES: [ModelRate; 10] = [
    ModelRate::new("gpt-6.2-astra", 8.0, 40.0),
    ModelRate::new("gpt-6.2-sol", 2.0, 10.0),
    ModelRate::new("gpt-6.1-sol", 2.0, 10.0),
    ModelRate::new("gpt-6.1-terra", 1.0, 5.0),
    ModelRate::new("gpt-6-astra", 10.0, 50.0),
    ModelRate::new("gpt-6-sol", 2.0, 10.0),
    ModelRate::new("gpt-6-luna", 0.10, 0.50),
    ModelRate::new("gpt-5.6-sol", 5.0, 30.0),
    ModelRate::new("gpt-5.6-terra", 2.0, 12.0),
    ModelRate::new("gpt-5.6-luna", 0.20, 1.20),
];

// Preserve the estimate on old mixed-model usage. New calls never use this bucket.
const LEGACY_RATE: ModelRate = ModelRate::new(LEGACY_USAGE_BUCKET, 5.0, 30.0);

pub(crate) fn rate_for_model(model_id: &str) -> Option<ModelRate> {
    MODEL_RATES
        .iter()
        .copied()
        .find(|rate| rate.model_id == model_id)
}

pub(crate) fn rate_for_bucket(bucket: &str) -> Option<ModelRate> {
    if bucket == LEGACY_USAGE_BUCKET {
        Some(LEGACY_RATE)
    } else {
        rate_for_model(bucket)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct UsageEstimate {
    pub(crate) usd: f64,
    pub(crate) unpriced_tokens: u64,
}

impl UsageEstimate {
    pub(crate) fn from_tool_tokens(
        rate: Option<ModelRate>,
        tool_input_tokens: u64,
        tool_output_tokens: u64,
    ) -> Self {
        let Some(rate) = rate else {
            return Self {
                usd: 0.0,
                unpriced_tokens: tool_input_tokens.saturating_add(tool_output_tokens),
            };
        };
        // LLM output becomes tool input; tool output goes back in as LLM input.
        Self {
            usd: (tool_input_tokens as f64 * rate.output_usd_per_million
                + tool_output_tokens as f64 * rate.input_usd_per_million)
                / 1_000_000.0,
            unpriced_tokens: 0,
        }
    }

    pub(crate) fn merge(&mut self, other: Self) {
        self.usd += other.usd;
        self.unpriced_tokens = self.unpriced_tokens.saturating_add(other.unpriced_tokens);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_input_uses_the_llm_output_rate_and_tool_output_uses_input() {
        let rate = rate_for_model("gpt-6.2-astra").unwrap();
        let estimate = UsageEstimate::from_tool_tokens(Some(rate), 100_000, 10_000);
        assert!((estimate.usd - 4.08).abs() < 1e-12);
        assert_eq!(estimate.unpriced_tokens, 0);

        let estimate = UsageEstimate::from_tool_tokens(None, 100_000, 10_000);
        assert_eq!(estimate.usd, 0.0);
        assert_eq!(estimate.unpriced_tokens, 110_000);
    }

    #[test]
    fn legacy_rate_is_only_available_for_historical_totals() {
        assert!(rate_for_model(LEGACY_USAGE_BUCKET).is_none());
        let estimate =
            UsageEstimate::from_tool_tokens(rate_for_bucket(LEGACY_USAGE_BUCKET), 100, 20);
        assert!((estimate.usd - 0.0031).abs() < 1e-12);
        assert_eq!(estimate.unpriced_tokens, 0);
        assert!(rate_for_bucket(UNPRICED_USAGE_BUCKET).is_none());
    }
}

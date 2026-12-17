/// `UsageProviderKind` in packages/contracts/src/usage.ts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsageProviderKind {
    Claude,
    Codex,
    Grok,
    Cursor,
    Opencode,
    Kilo,
    Antigravity,
    Pi,
    Omp,
    Muse,
}

impl UsageProviderKind {
    /// The wire string: "claude", "codex", "grok", "cursor", "opencode", "kilo",
    /// "antigravity", "pi", "omp", "muse".
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Grok => "grok",
            Self::Cursor => "cursor",
            Self::Opencode => "opencode",
            Self::Kilo => "kilo",
            Self::Antigravity => "antigravity",
            Self::Pi => "pi",
            Self::Omp => "omp",
            Self::Muse => "muse",
        }
    }
}

/// `UsageSpeed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsageSpeed {
    Standard,
    Fast,
    Ultrafast,
}

/// `UsageTokenTotals`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct UsageTokenTotals {
    pub uncached_input_tokens: u64,
    pub cached_input_tokens: u64,
    pub cache_creation_tokens: u64,
    pub output_tokens: u64,
    pub reasoning_tokens: u64,
}

/// `UsageRecord`. JS numbers stay `f64` where Node keeps fractions.
#[derive(Debug, Clone, PartialEq)]
pub struct UsageRecord {
    pub provider: UsageProviderKind,
    pub timestamp_ms: f64,
    pub model: String,
    pub rate_model: Option<String>,
    pub session_id: String,
    pub totals: UsageTokenTotals,
    pub cache_creation_1h_tokens: Option<u64>,
    pub reported_cost_usd: Option<f64>,
    pub speed: UsageSpeed,
    pub unresolved_service_tier_turn_id: Option<String>,
    pub dedupe_key: Option<String>,
}

/// `totalTokens`: uncached + cached + cache creation + output (reasoning is part of output).
pub fn total_tokens(totals: &UsageTokenTotals) -> u64 {
    totals.uncached_input_tokens
        + totals.cached_input_tokens
        + totals.cache_creation_tokens
        + totals.output_tokens
}

/// `tokenCount`: a finite number > 0, truncated toward zero; anything else is 0.
pub fn token_count(value: Option<&serde_json::Value>) -> u64 {
    match value.and_then(serde_json::Value::as_f64) {
        Some(value) if value.is_finite() && value > 0.0 => value.trunc() as u64,
        _ => 0,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    #[test]
    fn wire_names_and_token_helpers() {
        assert_eq!(UsageProviderKind::Claude.as_str(), "claude");
        assert_eq!(UsageProviderKind::Codex.as_str(), "codex");
        assert_eq!(UsageProviderKind::Grok.as_str(), "grok");
        assert_eq!(UsageProviderKind::Cursor.as_str(), "cursor");
        assert_eq!(UsageProviderKind::Opencode.as_str(), "opencode");
        assert_eq!(UsageProviderKind::Kilo.as_str(), "kilo");
        assert_eq!(UsageProviderKind::Antigravity.as_str(), "antigravity");
        assert_eq!(UsageProviderKind::Pi.as_str(), "pi");
        assert_eq!(UsageProviderKind::Omp.as_str(), "omp");
        assert_eq!(UsageProviderKind::Muse.as_str(), "muse");

        assert_eq!(
            total_tokens(&UsageTokenTotals {
                uncached_input_tokens: 1,
                cached_input_tokens: 2,
                cache_creation_tokens: 3,
                output_tokens: 4,
                reasoning_tokens: 100,
            }),
            10
        );
        assert_eq!(token_count(Some(&json!(5.9))), 5);
        assert_eq!(token_count(Some(&json!("5"))), 0);
        assert_eq!(token_count(Some(&json!(0))), 0);
        assert_eq!(token_count(Some(&json!(-2))), 0);
        assert_eq!(token_count(None), 0);
    }
}

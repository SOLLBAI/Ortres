//! Ported from `packages/provider-acp/src/server/textFlushInterval.ts`.

const BASE_MS: u64 = 50;
const MAX_MS: u64 = 1_000;
const STREAMS_PER_STEP: u64 = 50;

/// Every text snapshot carries the whole message, so hundreds of streams flushing every 50 ms
/// churn gigabytes of strings. The interval grows by 50 ms per 50 open streams, up to 1 s.
pub fn acp_text_flush_interval_ms(open_streams: u64) -> u64 {
    let steps = open_streams.div_ceil(STREAMS_PER_STEP).max(1);
    BASE_MS.saturating_mul(steps).min(MAX_MS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_50_ms_for_up_to_50_streams_and_grows_to_1_s() {
        assert_eq!(acp_text_flush_interval_ms(0), 50);
        assert_eq!(acp_text_flush_interval_ms(50), 50);
        assert_eq!(acp_text_flush_interval_ms(51), 100);
        assert_eq!(acp_text_flush_interval_ms(500), 500);
        assert_eq!(acp_text_flush_interval_ms(5000), 1_000);
    }
}

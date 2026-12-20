#![allow(dead_code)]
//! Port of `packages/provider-cursor/src/server/CursorAccountReader.ts`.

use crate::usage_record::UsageRecord;

/// `CursorCredentialSource` (`packages/provider-cursor/src/server/accountCache.ts`) is
/// `{ kind: "apiKey"; apiKey: string }`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CursorCredentialSource {
    pub kind: String,
    pub api_key: String,
}

/// `CursorAccountUsageReadResult` (`packages/provider-cursor/src/server/accountUsage.ts`).
#[derive(Debug, Clone, PartialEq)]
pub struct CursorAccountUsageReadResult {
    pub account_key: Option<String>,
    pub records: Vec<UsageRecord>,
    pub missing: bool,
    pub error: Option<String>,
}

/// `CursorAccountReader` (`Context.Service` tagged `@ortres/provider-cursor/server/CursorAccountReader`).
#[allow(async_fn_in_trait)]
pub trait CursorAccountReader {
    async fn read(
        &self,
        credential_source: &CursorCredentialSource,
        since_ms: f64,
        until_ms: f64,
    ) -> CursorAccountUsageReadResult;
}

// NOT DONE: `layer` builds the service from `makeCursorAccountUsageReader` (accountUsage.ts)
// with the effect `Digest` and `HttpClient` services. That reader is not ported: #1211 ported
// only `cursorRateModel` from accountUsage.ts, and `CursorCredentialSource` comes from
// accountCache.ts (#1921, open). `layer` is listed under NOT DONE in the report.

#[cfg(test)]
mod tests {
    use super::*;

    struct RecordingReader;

    impl CursorAccountReader for RecordingReader {
        async fn read(
            &self,
            credential_source: &CursorCredentialSource,
            since_ms: f64,
            until_ms: f64,
        ) -> CursorAccountUsageReadResult {
            CursorAccountUsageReadResult {
                account_key: Some(format!(
                    "{}:{since_ms}:{until_ms}",
                    credential_source.api_key
                )),
                records: Vec::new(),
                missing: false,
                error: None,
            }
        }
    }

    #[tokio::test]
    async fn read_receives_the_credential_source_and_date_window() {
        let credential_source = CursorCredentialSource {
            kind: "apiKey".to_string(),
            api_key: "cursor-key".to_string(),
        };
        let result = RecordingReader
            .read(&credential_source, 1_000.0, 2_000.0)
            .await;
        assert_eq!(result.account_key.as_deref(), Some("cursor-key:1000:2000"));
        assert!(result.records.is_empty());
        assert!(!result.missing);
        assert_eq!(result.error, None);
    }
}

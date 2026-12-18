#![allow(dead_code)]

//! Ported from `packages/provider-core/src/server/ProviderEventLoggers.ts`.

#[derive(Debug, Clone)]
pub struct EventNdjsonLogger {
    pub file_path: String,
    // In Rust, write/close are async functions; for simplicity store as closures in real impl.
    // For this port we keep file_path and define trait-like behavior via methods.
}

impl EventNdjsonLogger {
    pub fn new(file_path: String) -> Self {
        Self { file_path }
    }
}

#[derive(Debug, Clone)]
pub struct ProviderEventLoggers {
    pub native: Option<EventNdjsonLogger>,
    pub canonical: Option<EventNdjsonLogger>,
}

pub fn no_op_provider_event_loggers() -> ProviderEventLoggers {
    ProviderEventLoggers {
        native: None,
        canonical: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_op_has_none() {
        let loggers = no_op_provider_event_loggers();
        assert!(loggers.native.is_none());
        assert!(loggers.canonical.is_none());
    }
}

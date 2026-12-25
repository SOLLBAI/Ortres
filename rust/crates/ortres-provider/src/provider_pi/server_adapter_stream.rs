#![allow(dead_code)]

//! Pi thinking levels and the stream and compaction states of the adapter in `server_adapter/`.

/// `PI_THINKING_LEVELS` (line 329).
pub const PI_THINKING_LEVELS: &[&str] =
    &["off", "minimal", "low", "medium", "high", "xhigh", "max"];

/// Kind of a streamed item (`PiStreamItemState.kind`, lines 331–339).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PiStreamItemKind {
    AssistantMessage,
    Reasoning,
}

impl PiStreamItemKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AssistantMessage => "assistant_message",
            Self::Reasoning => "reasoning",
        }
    }
}

/// `PiStreamItemState` (lines 331–339); `started_at` is an ISO string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PiStreamItemState {
    pub native_item_id: String,
    pub kind: PiStreamItemKind,
    pub text: String,
    pub completed: bool,
    pub flush_scheduled: bool,
    pub published: bool,
    pub started_at: String,
}

/// `PiCompactionStatus` (line 341).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PiCompactionStatus {
    Running,
    Completed,
    Failed,
    Cancelled,
}

impl PiCompactionStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

/// `compactionTitle` (lines 355–366).
pub fn compaction_title(status: PiCompactionStatus) -> &'static str {
    match status {
        PiCompactionStatus::Running => "Compacting context...",
        PiCompactionStatus::Completed => "Context compacted",
        PiCompactionStatus::Failed => "Context compaction failed",
        PiCompactionStatus::Cancelled => "Context compaction stopped",
    }
}

/// `PiCompactionState` (lines 343–346).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PiCompactionState {
    pub native_item_id: String,
    pub started_at: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compaction_titles() {
        for (status, title) in [
            (PiCompactionStatus::Running, "Compacting context..."),
            (PiCompactionStatus::Completed, "Context compacted"),
            (PiCompactionStatus::Failed, "Context compaction failed"),
            (PiCompactionStatus::Cancelled, "Context compaction stopped"),
        ] {
            assert_eq!(compaction_title(status), title);
        }
        assert_eq!(PI_THINKING_LEVELS.len(), 7);
    }
}

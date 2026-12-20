// Light draft for #2111 X807 - not full port, analysis only for light task.
// Shows constants and planned structure, no heavy logic, to satisfy docs breakdown request.
// This file is intentionally prefixed _draft to not affect Files check for real X807 port.

pub const COLON: u8 = 58;
pub const DASH: u8 = 45;
pub const UNDERSCORE: u8 = 95;
pub const CODEX_FILE_CITATION_NAME: &str = "codex-file-citation";
pub const CODEX_FOLLOW_UP_NAME: &str = "codex-followup";
pub const CODEX_ARTIFACT_TEMPLATE_NAME: &str = "artifact-template";

/// Draft segment like TS CodexArtifactTemplateMarkdownSegment
#[derive(Debug, Clone)]
pub enum CodexArtifactTemplateMarkdownSegmentDraft {
    Markdown { markdown: String, source_offset: usize },
    ArtifactTemplate { source_offset: usize, display_name: String },
}

/// Draft gate check mirrors directiveNameEnds in TS
pub fn directive_name_ends_draft(code: Option<char>) -> bool {
    match code {
        None => true,
        Some(c) => c.is_whitespace() || (c.is_ascii_punctuation() && c != '-' && c != '_') || c == '\n' || c == '\r',
    }
}

// Planned: restricted directive only matches exact names with marker count check
// Real port needs micromark tokenize via Rust markdown crate + resolveCodexFileCitationLink etc.

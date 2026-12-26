#![allow(dead_code)]
//! Project commands, ported from
//! `apps/server/src/orchestration-v2/ProjectCommands.ts`.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub const MAX_SCRIPT_ID_LENGTH: usize = 24;

/// `ProjectId` / `CommandId` / `EventId` are branded strings in contracts.
pub type ProjectId = String;
pub type CommandId = String;
pub type EventId = String;
pub type ThreadEnvMode = String;

/// `ProjectScript`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectScript {
    pub id: String,
    pub name: String,
    pub command: String,
    pub icon: String,
    pub run_on_worktree_create: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_on_settle: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop_on_settle: Option<bool>,
    #[serde(rename = "async", skip_serializing_if = "Option::is_none")]
    pub r#async: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_open_preview: Option<bool>,
}

/// `ProjectTrackedFolder`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectTrackedFolder {
    pub path: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub discovered: Option<bool>,
}

/// `ProjectIconOverride`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum ProjectIconOverride {
    #[serde(rename = "lucide")]
    Lucide { name: String, color: String },
    #[serde(rename = "emoji")]
    Emoji { emoji: String },
    #[serde(rename = "monogram")]
    Monogram { text: String, color: String },
}

/// `ProjectRow` from `ProjectStore.ts`.
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectRow {
    pub project_id: ProjectId,
    pub title: String,
    pub has_custom_title: bool,
    pub workspace_root: String,
    pub default_model_selection: Option<Value>,
    pub default_thread_env_mode: Option<ThreadEnvMode>,
    pub auto_pull: bool,
    pub favicon_path: Option<String>,
    pub project_icon: Option<ProjectIconOverride>,
    pub scripts: Vec<ProjectScript>,
    pub tracked_folders: Vec<ProjectTrackedFolder>,
    pub pinned_at: Option<String>,
    pub archived_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub deleted_at: Option<String>,
}

/// `ProjectCreateCommand`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ProjectCreateCommand {
    pub command_id: CommandId,
    pub project_id: ProjectId,
    pub title: String,
    pub workspace_root: String,
    pub scripts: Option<Vec<ProjectScript>>,
    pub tracked_folders: Option<Vec<ProjectTrackedFolder>>,
}

/// `ProjectMetaUpdateCommand`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ProjectMetaUpdateCommand {
    pub command_id: CommandId,
    pub project_id: ProjectId,
    pub title: Option<String>,
    pub workspace_root: Option<String>,
    /// `Some(None)` = clear to null; `Some(Some(value))` = set; `None` = leave unchanged.
    pub default_model_selection: Option<Option<Value>>,
    pub default_thread_env_mode: Option<Option<ThreadEnvMode>>,
    pub auto_pull: Option<bool>,
    pub favicon_path: Option<Option<String>>,
    pub project_icon: Option<Option<ProjectIconOverride>>,
    pub scripts: Option<Vec<ProjectScript>>,
    pub tracked_folders: Option<Vec<ProjectTrackedFolder>>,
    pub pinned: Option<bool>,
    pub archived: Option<bool>,
}

/// `ProjectDeleteCommand`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ProjectDeleteCommand {
    pub command_id: CommandId,
    pub project_id: ProjectId,
}

/// `ProjectCommand`.
#[derive(Debug, Clone, PartialEq)]
pub enum ProjectCommand {
    Create(ProjectCreateCommand),
    MetaUpdate(ProjectMetaUpdateCommand),
    Delete(ProjectDeleteCommand),
}

impl ProjectCommand {
    pub fn command_type(&self) -> &'static str {
        match self {
            Self::Create(_) => "project.create",
            Self::MetaUpdate(_) => "project.meta.update",
            Self::Delete(_) => "project.delete",
        }
    }

    pub fn command_id(&self) -> &str {
        match self {
            Self::Create(command) => &command.command_id,
            Self::MetaUpdate(command) => &command.command_id,
            Self::Delete(command) => &command.command_id,
        }
    }

    pub fn project_id(&self) -> &str {
        match self {
            Self::Create(command) => &command.project_id,
            Self::MetaUpdate(command) => &command.project_id,
            Self::Delete(command) => &command.project_id,
        }
    }
}

/// `ProjectCommandInvariantError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectCommandInvariantError {
    pub command_type: String,
    pub detail: String,
}

impl ProjectCommandInvariantError {
    pub fn message(&self) -> String {
        format!(
            "Project command invariant failed ({}): {}",
            self.command_type, self.detail
        )
    }
}

/// `ProjectCommandMissingProjectError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectCommandMissingProjectError {
    pub command_type: String,
    pub project_id: ProjectId,
}

impl ProjectCommandMissingProjectError {
    pub fn message(&self) -> String {
        format!(
            "Project '{}' does not exist for command '{}'.",
            self.project_id, self.command_type
        )
    }
}

/// `ProjectWorkspaceConflictError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectWorkspaceConflictError {
    pub workspace_root: String,
    pub conflicting_project_id: ProjectId,
}

impl ProjectWorkspaceConflictError {
    pub fn message(&self) -> String {
        format!(
            "Active project '{}' already exists for workspace root '{}'.",
            self.conflicting_project_id, self.workspace_root
        )
    }
}

/// `ProjectCommandRejection`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectCommandRejection {
    Invariant(ProjectCommandInvariantError),
    MissingProject(ProjectCommandMissingProjectError),
    WorkspaceConflict(ProjectWorkspaceConflictError),
}

impl ProjectCommandRejection {
    pub fn tag(&self) -> &'static str {
        match self {
            Self::Invariant(_) => "ProjectCommandInvariantError",
            Self::MissingProject(_) => "ProjectCommandMissingProjectError",
            Self::WorkspaceConflict(_) => "ProjectWorkspaceConflictError",
        }
    }

    pub fn message(&self) -> String {
        match self {
            Self::Invariant(error) => error.message(),
            Self::MissingProject(error) => error.message(),
            Self::WorkspaceConflict(error) => error.message(),
        }
    }
}

/// `encodeProjectCommandRejection`: JSON of the tagged error.
pub fn encode_project_command_rejection(rejection: &ProjectCommandRejection) -> String {
    let mut map = Map::new();
    map.insert("_tag".to_owned(), Value::String(rejection.tag().to_owned()));
    match rejection {
        ProjectCommandRejection::Invariant(error) => {
            map.insert(
                "commandType".to_owned(),
                Value::String(error.command_type.clone()),
            );
            map.insert("detail".to_owned(), Value::String(error.detail.clone()));
        }
        ProjectCommandRejection::MissingProject(error) => {
            map.insert(
                "commandType".to_owned(),
                Value::String(error.command_type.clone()),
            );
            map.insert(
                "projectId".to_owned(),
                Value::String(error.project_id.clone()),
            );
        }
        ProjectCommandRejection::WorkspaceConflict(error) => {
            map.insert(
                "workspaceRoot".to_owned(),
                Value::String(error.workspace_root.clone()),
            );
            map.insert(
                "conflictingProjectId".to_owned(),
                Value::String(error.conflicting_project_id.clone()),
            );
        }
    }
    serde_json::to_string(&Value::Object(map)).unwrap_or_default()
}

/// `decodeProjectCommandRejection`: `None` for invalid JSON or a value the schema rejects.
pub fn decode_project_command_rejection(raw: &str) -> Option<ProjectCommandRejection> {
    let value: Value = serde_json::from_str(raw).ok()?;
    let object = value.as_object()?;
    let tag = object.get("_tag")?.as_str()?;
    match tag {
        "ProjectCommandInvariantError" => Some(ProjectCommandRejection::Invariant(
            ProjectCommandInvariantError {
                command_type: object.get("commandType")?.as_str()?.to_owned(),
                detail: object.get("detail")?.as_str()?.to_owned(),
            },
        )),
        "ProjectCommandMissingProjectError" => Some(ProjectCommandRejection::MissingProject(
            ProjectCommandMissingProjectError {
                command_type: object.get("commandType")?.as_str()?.to_owned(),
                project_id: object.get("projectId")?.as_str()?.to_owned(),
            },
        )),
        "ProjectWorkspaceConflictError" => Some(ProjectCommandRejection::WorkspaceConflict(
            ProjectWorkspaceConflictError {
                workspace_root: object.get("workspaceRoot")?.as_str()?.to_owned(),
                conflicting_project_id: object.get("conflictingProjectId")?.as_str()?.to_owned(),
            },
        )),
        _ => None,
    }
}

/// `ProjectCommandState`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ProjectCommandState {
    pub project: Option<ProjectRow>,
    pub workspace_owner: Option<ProjectRow>,
}

/// `UnsequencedProjectEvent`: an `ApplicationProjectEvent` without `sequence`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnsequencedProjectEvent {
    pub event_id: EventId,
    pub aggregate_kind: String,
    pub aggregate_id: ProjectId,
    pub occurred_at: String,
    pub command_id: CommandId,
    pub causation_event_id: Option<EventId>,
    pub correlation_id: CommandId,
    pub metadata: Map<String, Value>,
    #[serde(rename = "type")]
    pub event_type: String,
    pub payload: Map<String, Value>,
}

fn is_ascii_lower_alnum(byte: u8) -> bool {
    byte.is_ascii_lowercase() || byte.is_ascii_digit()
}

/// `isScriptRunCommand` for `SCRIPT_RUN_COMMAND_PATTERN`.
pub fn is_script_run_command(command: &str) -> bool {
    let Some(rest) = command.strip_prefix("script.") else {
        return false;
    };
    let Some(id) = rest.strip_suffix(".run") else {
        return false;
    };
    if id.is_empty() || id.len() > MAX_SCRIPT_ID_LENGTH {
        return false;
    }
    let bytes = id.as_bytes();
    bytes
        .first()
        .is_some_and(|byte| is_ascii_lower_alnum(*byte))
        && bytes
            .iter()
            .all(|byte| is_ascii_lower_alnum(*byte) || *byte == b'-')
}

fn is_combining_mark(ch: char) -> bool {
    matches!(
        ch as u32,
        0x0300..=0x036F
            | 0x0483..=0x0489
            | 0x0591..=0x05BD
            | 0x05BF
            | 0x05C1..=0x05C2
            | 0x05C4..=0x05C5
            | 0x05C7
            | 0x0610..=0x061A
            | 0x064B..=0x065F
            | 0x0670
            | 0x06D6..=0x06DC
            | 0x06DF..=0x06E4
            | 0x06E7..=0x06E8
            | 0x06EA..=0x06ED
            | 0x0711
            | 0x0730..=0x074A
            | 0x07A6..=0x07B0
            | 0x07EB..=0x07F3
            | 0x0816..=0x0819
            | 0x081B..=0x0823
            | 0x0825..=0x0827
            | 0x0829..=0x082D
            | 0x0859..=0x085B
            | 0x08D3..=0x08E1
            | 0x08E3..=0x0902
            | 0x093A
            | 0x093C
            | 0x0941..=0x0948
            | 0x094D
            | 0x0951..=0x0957
            | 0x0962..=0x0963
            | 0x0981
            | 0x09BC
            | 0x09C1..=0x09C4
            | 0x09CD
            | 0x09E2..=0x09E3
            | 0x0A01..=0x0A02
            | 0x0A3C
            | 0x0A41..=0x0A42
            | 0x0A47..=0x0A48
            | 0x0A4B..=0x0A4D
            | 0x0A51
            | 0x0A70..=0x0A71
            | 0x0A75
            | 0x0A81..=0x0A82
            | 0x0ABC
            | 0x0AC1..=0x0AC5
            | 0x0AC7..=0x0AC8
            | 0x0ACD
            | 0x0AE2..=0x0AE3
            | 0x0B01
            | 0x0B3C
            | 0x0B3F
            | 0x0B41..=0x0B44
            | 0x0B4D
            | 0x0B56
            | 0x0B62..=0x0B63
            | 0x0B82
            | 0x0BC0
            | 0x0BCD
            | 0x0C00
            | 0x0C04
            | 0x0C3E..=0x0C40
            | 0x0C46..=0x0C48
            | 0x0C4A..=0x0C4D
            | 0x0C55..=0x0C56
            | 0x0C62..=0x0C63
            | 0x0C81
            | 0x0CBC
            | 0x0CBF
            | 0x0CC6
            | 0x0CCC..=0x0CCD
            | 0x0CE2..=0x0CE3
            | 0x0D00..=0x0D01
            | 0x0D3B..=0x0D3C
            | 0x0D41..=0x0D44
            | 0x0D4D
            | 0x0D62..=0x0D63
            | 0x0DCA
            | 0x0DD2..=0x0DD4
            | 0x0DD6
            | 0x0E31
            | 0x0E34..=0x0E3A
            | 0x0E47..=0x0E4E
            | 0x0EB1
            | 0x0EB4..=0x0EBC
            | 0x0EC8..=0x0ECD
            | 0x0F18..=0x0F19
            | 0x0F35
            | 0x0F37
            | 0x0F39
            | 0x0F71..=0x0F7E
            | 0x0F80..=0x0F84
            | 0x0F86..=0x0F87
            | 0x0F8D..=0x0F97
            | 0x0F99..=0x0FBC
            | 0x0FC6
            | 0x102D..=0x1030
            | 0x1032..=0x1037
            | 0x1039..=0x103A
            | 0x103D..=0x103E
            | 0x1058..=0x1059
            | 0x105E..=0x1060
            | 0x1071..=0x1074
            | 0x1082
            | 0x1085..=0x1086
            | 0x108D
            | 0x109D
            | 0x135D..=0x135F
            | 0x1712..=0x1714
            | 0x1732..=0x1734
            | 0x1752..=0x1753
            | 0x1772..=0x1773
            | 0x17B4..=0x17B5
            | 0x17B7..=0x17BD
            | 0x17C6
            | 0x17C9..=0x17D3
            | 0x17DD
            | 0x180B..=0x180D
            | 0x1885..=0x1886
            | 0x18A9
            | 0x1920..=0x1922
            | 0x1927..=0x1928
            | 0x1932
            | 0x1939..=0x193B
            | 0x1A17..=0x1A18
            | 0x1A1B
            | 0x1A56
            | 0x1A58..=0x1A5E
            | 0x1A60
            | 0x1A62
            | 0x1A65..=0x1A6C
            | 0x1A73..=0x1A7C
            | 0x1A7F
            | 0x1AB0..=0x1ABE
            | 0x1B00..=0x1B03
            | 0x1B34
            | 0x1B36..=0x1B3A
            | 0x1B3C
            | 0x1B42
            | 0x1B6B..=0x1B73
            | 0x1B80..=0x1B81
            | 0x1BA2..=0x1BA5
            | 0x1BA8..=0x1BA9
            | 0x1BAB..=0x1BAD
            | 0x1BE6
            | 0x1BE8..=0x1BE9
            | 0x1BED
            | 0x1BEF..=0x1BF1
            | 0x1C2C..=0x1C33
            | 0x1C36..=0x1C37
            | 0x1CD0..=0x1CD2
            | 0x1CD4..=0x1CE0
            | 0x1CE2..=0x1CE8
            | 0x1CED
            | 0x1CF4
            | 0x1CF8..=0x1CF9
            | 0x1DC0..=0x1DF9
            | 0x1DFB..=0x1DFF
            | 0x20D0..=0x20F0
            | 0x2CEF..=0x2CF1
            | 0x2D7F
            | 0x2DE0..=0x2DFF
            | 0x302A..=0x302D
            | 0x3099..=0x309A
            | 0xA66F
            | 0xA674..=0xA67D
            | 0xA69E..=0xA69F
            | 0xA6F0..=0xA6F1
            | 0xA802
            | 0xA806
            | 0xA80B
            | 0xA825..=0xA826
            | 0xA8C4..=0xA8C5
            | 0xA8E0..=0xA8F1
            | 0xA926..=0xA92D
            | 0xA947..=0xA951
            | 0xA980..=0xA982
            | 0xA9B3
            | 0xA9B6..=0xA9B9
            | 0xA9BC..=0xA9BD
            | 0xA9E5
            | 0xAA29..=0xAA2E
            | 0xAA31..=0xAA32
            | 0xAA35..=0xAA36
            | 0xAA43
            | 0xAA4C
            | 0xAA7C
            | 0xAAB0
            | 0xAAB2..=0xAAB4
            | 0xAAB7..=0xAAB8
            | 0xAABE..=0xAABF
            | 0xAAC1
            | 0xAAEC..=0xAAED
            | 0xAAF6
            | 0xABE5
            | 0xABE8
            | 0xABED
            | 0xFB1E
            | 0xFE00..=0xFE0F
            | 0xFE20..=0xFE2F
            | 0x101FD
            | 0x102E0
            | 0x10376..=0x1037A
            | 0x10A01..=0x10A03
            | 0x10A05..=0x10A06
            | 0x10A0C..=0x10A0F
            | 0x10A38..=0x10A3A
            | 0x10A3F
            | 0x10AE5..=0x10AE6
            | 0x11001
            | 0x11038..=0x11046
            | 0x1107F..=0x11081
            | 0x110B3..=0x110B6
            | 0x110B9..=0x110BA
            | 0x11100..=0x11102
            | 0x11127..=0x1112B
            | 0x1112D..=0x11134
            | 0x11173
            | 0x11180..=0x11181
            | 0x111B6..=0x111BE
            | 0x111CA..=0x111CC
            | 0x1122F..=0x11231
            | 0x11234
            | 0x11236..=0x11237
            | 0x1123E
            | 0x112DF
            | 0x112E3..=0x112EA
            | 0x11300..=0x11301
            | 0x1133C
            | 0x11340
            | 0x11366..=0x1136C
            | 0x11370..=0x11374
            | 0x11438..=0x1143F
            | 0x11442..=0x11444
            | 0x11446
            | 0x114B3..=0x114B8
            | 0x114BA
            | 0x114BF..=0x114C0
            | 0x114C2..=0x114C3
            | 0x115B2..=0x115B5
            | 0x115BC..=0x115BD
            | 0x115BF..=0x115C0
            | 0x115DC..=0x115DD
            | 0x11633..=0x1163A
            | 0x1163D
            | 0x1163F..=0x11640
            | 0x116AB
            | 0x116AD
            | 0x116B0..=0x116B5
            | 0x116B7
            | 0x1171D..=0x1171F
            | 0x11722..=0x11725
            | 0x11727..=0x1172B
            | 0x1182F..=0x11837
            | 0x11839..=0x1183A
            | 0x119D4..=0x119D7
            | 0x119DA..=0x119DB
            | 0x119E0
            | 0x11A01..=0x11A0A
            | 0x11A33..=0x11A38
            | 0x11A3B..=0x11A3E
            | 0x11A47
            | 0x11A51..=0x11A56
            | 0x11A59..=0x11A5B
            | 0x11A8A..=0x11A96
            | 0x11A98..=0x11A99
            | 0x11C30..=0x11C36
            | 0x11C38..=0x11C3D
            | 0x11C3F
            | 0x11C92..=0x11CA7
            | 0x11CAA..=0x11CB0
            | 0x11CB2..=0x11CB3
            | 0x11CB5..=0x11CB6
            | 0x11D31..=0x11D36
            | 0x11D3A
            | 0x11D3C..=0x11D3D
            | 0x11D3F..=0x11D45
            | 0x11D47
            | 0x11D90..=0x11D91
            | 0x11D95
            | 0x11D97
            | 0x11EF3..=0x11EF4
            | 0x16AF0..=0x16AF4
            | 0x16B30..=0x16B36
            | 0x16F4F
            | 0x16F8F..=0x16F92
            | 0x16FE4
            | 0x1BC9D..=0x1BC9E
            | 0x1D167..=0x1D169
            | 0x1D17B..=0x1D182
            | 0x1D185..=0x1D18B
            | 0x1D1AA..=0x1D1AD
            | 0x1D242..=0x1D244
            | 0x1DA00..=0x1DA36
            | 0x1DA3B..=0x1DA6C
            | 0x1DA75
            | 0x1DA84
            | 0x1DA9B..=0x1DA9F
            | 0x1DAA1..=0x1DAAF
            | 0x1E000..=0x1E006
            | 0x1E008..=0x1E018
            | 0x1E01B..=0x1E021
            | 0x1E023..=0x1E024
            | 0x1E026..=0x1E02A
            | 0x1E130..=0x1E136
            | 0x1E2EC..=0x1E2EF
            | 0x1E8D0..=0x1E8D6
            | 0x1E944..=0x1E94A
            | 0xE0100..=0xE01EF
    )
}

fn is_emoji_modifier(ch: char) -> bool {
    matches!(ch as u32, 0x1F3FB..=0x1F3FF | 0xE0020..=0xE007F)
}

fn is_regional_indicator(ch: char) -> bool {
    matches!(ch as u32, 0x1F1E6..=0x1F1FF)
}

/// `monogramSegmenter` grapheme clusters (Intl.Segmenter granularity "grapheme").
fn monogram_segmenter(text: &str) -> Vec<&str> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut clusters: Vec<&str> = Vec::new();
    let mut start = 0usize;
    let mut index = 0usize;
    let mut join_next = false;
    let mut regional_pending = false;
    while index < chars.len() {
        let (byte_index, ch) = chars[index];
        if index > start {
            let previous = chars[index - 1].1;
            let attach = join_next
                || (previous == '\r' && ch == '\n')
                || is_combining_mark(ch)
                || is_emoji_modifier(ch)
                || ch == '\u{200D}'
                || (is_regional_indicator(ch) && regional_pending);
            if !attach {
                clusters.push(&text[start..byte_index]);
                start = byte_index;
                join_next = false;
                regional_pending = false;
            } else {
                join_next = ch == '\u{200D}';
            }
            if is_regional_indicator(ch) {
                regional_pending = !regional_pending;
            } else {
                regional_pending = false;
            }
        } else {
            join_next = ch == '\u{200D}';
            regional_pending = is_regional_indicator(ch);
        }
        index += 1;
    }
    if start < text.len() {
        clusters.push(&text[start..]);
    }
    clusters
}

fn script_value(script: &ProjectScript) -> Value {
    let mut map = Map::new();
    map.insert("id".to_owned(), Value::String(script.id.clone()));
    map.insert("name".to_owned(), Value::String(script.name.clone()));
    map.insert("command".to_owned(), Value::String(script.command.clone()));
    map.insert("icon".to_owned(), Value::String(script.icon.clone()));
    map.insert(
        "runOnWorktreeCreate".to_owned(),
        Value::Bool(script.run_on_worktree_create),
    );
    if let Some(value) = script.run_on_settle {
        map.insert("runOnSettle".to_owned(), Value::Bool(value));
    }
    if let Some(value) = script.stop_on_settle {
        map.insert("stopOnSettle".to_owned(), Value::Bool(value));
    }
    if let Some(value) = script.r#async {
        map.insert("async".to_owned(), Value::Bool(value));
    }
    if let Some(value) = &script.preview_url {
        map.insert("previewUrl".to_owned(), Value::String(value.clone()));
    }
    if let Some(value) = script.auto_open_preview {
        map.insert("autoOpenPreview".to_owned(), Value::Bool(value));
    }
    Value::Object(map)
}

fn scripts_value(scripts: &[ProjectScript]) -> Value {
    Value::Array(scripts.iter().map(script_value).collect())
}

fn tracked_folder_value(folder: &ProjectTrackedFolder) -> Value {
    let mut map = Map::new();
    map.insert("path".to_owned(), Value::String(folder.path.clone()));
    map.insert("name".to_owned(), Value::String(folder.name.clone()));
    if let Some(value) = folder.discovered {
        map.insert("discovered".to_owned(), Value::Bool(value));
    }
    Value::Object(map)
}

fn tracked_folders_value(folders: &[ProjectTrackedFolder]) -> Value {
    Value::Array(folders.iter().map(tracked_folder_value).collect())
}

fn icon_value(icon: &ProjectIconOverride) -> Value {
    let mut map = Map::new();
    match icon {
        ProjectIconOverride::Lucide { name, color } => {
            map.insert("kind".to_owned(), Value::String("lucide".to_owned()));
            map.insert("name".to_owned(), Value::String(name.clone()));
            map.insert("color".to_owned(), Value::String(color.clone()));
        }
        ProjectIconOverride::Emoji { emoji } => {
            map.insert("kind".to_owned(), Value::String("emoji".to_owned()));
            map.insert("emoji".to_owned(), Value::String(emoji.clone()));
        }
        ProjectIconOverride::Monogram { text, color } => {
            map.insert("kind".to_owned(), Value::String("monogram".to_owned()));
            map.insert("text".to_owned(), Value::String(text.clone()));
            map.insert("color".to_owned(), Value::String(color.clone()));
        }
    }
    Value::Object(map)
}

fn invariant(command: &ProjectCommand, detail: &str) -> ProjectCommandRejection {
    ProjectCommandRejection::Invariant(ProjectCommandInvariantError {
        command_type: command.command_type().to_owned(),
        detail: detail.to_owned(),
    })
}

fn missing_project(command: &ProjectCommand) -> ProjectCommandRejection {
    ProjectCommandRejection::MissingProject(ProjectCommandMissingProjectError {
        command_type: command.command_type().to_owned(),
        project_id: command.project_id().to_owned(),
    })
}

fn workspace_conflict(
    command: &ProjectCommand,
    state: &ProjectCommandState,
    workspace_root: &str,
) -> Option<ProjectCommandRejection> {
    match &state.workspace_owner {
        Some(owner) if owner.project_id != command.project_id() => Some(
            ProjectCommandRejection::WorkspaceConflict(ProjectWorkspaceConflictError {
                workspace_root: workspace_root.to_owned(),
                conflicting_project_id: owner.project_id.clone(),
            }),
        ),
        _ => None,
    }
}

fn base_event(
    command: &ProjectCommand,
    event_id: &str,
    occurred_at: &str,
    event_type: &str,
    payload: Map<String, Value>,
) -> UnsequencedProjectEvent {
    UnsequencedProjectEvent {
        event_id: event_id.to_owned(),
        aggregate_kind: "project".to_owned(),
        aggregate_id: command.project_id().to_owned(),
        occurred_at: occurred_at.to_owned(),
        command_id: command.command_id().to_owned(),
        causation_event_id: None,
        correlation_id: command.command_id().to_owned(),
        metadata: Map::new(),
        event_type: event_type.to_owned(),
        payload,
    }
}

/// `planProjectCommand`.
pub fn plan_project_command(
    command: &ProjectCommand,
    state: &ProjectCommandState,
    event_id: &str,
    now: &str,
) -> Result<UnsequencedProjectEvent, ProjectCommandRejection> {
    let occurred_at = now;
    let active_project = state
        .project
        .as_ref()
        .filter(|project| project.deleted_at.is_none());

    match command {
        ProjectCommand::Create(create) => {
            if state.project.is_some() {
                return Err(invariant(
                    command,
                    &format!(
                        "Project '{}' already exists and cannot be created twice.",
                        create.project_id
                    ),
                ));
            }
            if let Some(conflict) = workspace_conflict(command, state, &create.workspace_root) {
                return Err(conflict);
            }
            let mut payload = Map::new();
            payload.insert(
                "projectId".to_owned(),
                Value::String(create.project_id.clone()),
            );
            payload.insert("title".to_owned(), Value::String(create.title.clone()));
            payload.insert(
                "workspaceRoot".to_owned(),
                Value::String(create.workspace_root.clone()),
            );
            payload.insert("defaultModelSelection".to_owned(), Value::Null);
            payload.insert("faviconPath".to_owned(), Value::Null);
            payload.insert("projectIcon".to_owned(), Value::Null);
            payload.insert(
                "scripts".to_owned(),
                match &create.scripts {
                    Some(scripts) => scripts_value(scripts),
                    None => Value::Array(Vec::new()),
                },
            );
            if let Some(folders) = &create.tracked_folders
                && !folders.is_empty()
            {
                payload.insert("trackedFolders".to_owned(), tracked_folders_value(folders));
            }
            payload.insert(
                "createdAt".to_owned(),
                Value::String(occurred_at.to_owned()),
            );
            payload.insert(
                "updatedAt".to_owned(),
                Value::String(occurred_at.to_owned()),
            );
            Ok(base_event(
                command,
                event_id,
                occurred_at,
                "project.created",
                payload,
            ))
        }
        ProjectCommand::MetaUpdate(update) => {
            let Some(project) = active_project else {
                return Err(missing_project(command));
            };
            if let Some(Some(ProjectIconOverride::Monogram { text, .. })) = &update.project_icon
                && monogram_segmenter(text).len() > 2
            {
                return Err(invariant(
                    command,
                    "Project monograms must contain at most two characters.",
                ));
            }
            if let Some(scripts) = &update.scripts {
                let existing_ids: HashSet<&str> = project
                    .scripts
                    .iter()
                    .map(|script| script.id.as_str())
                    .collect();
                for script in scripts {
                    if !existing_ids.contains(script.id.as_str())
                        && !is_script_run_command(&format!("script.{}.run", script.id))
                    {
                        return Err(invariant(
                            command,
                            &format!(
                                "Script IDs must be 1-{MAX_SCRIPT_ID_LENGTH} lowercase letters, digits or hyphens, starting with a letter or digit (got {} characters).",
                                script.id.encode_utf16().count()
                            ),
                        ));
                    }
                }
            }
            if let Some(workspace_root) = &update.workspace_root
                && let Some(conflict) = workspace_conflict(command, state, workspace_root)
            {
                return Err(conflict);
            }

            let mut payload = Map::new();
            payload.insert(
                "projectId".to_owned(),
                Value::String(update.project_id.clone()),
            );
            if let Some(title) = &update.title {
                payload.insert("title".to_owned(), Value::String(title.clone()));
            }
            if let Some(workspace_root) = &update.workspace_root {
                payload.insert(
                    "workspaceRoot".to_owned(),
                    Value::String(workspace_root.clone()),
                );
            }
            if let Some(selection) = &update.default_model_selection {
                payload.insert(
                    "defaultModelSelection".to_owned(),
                    match selection {
                        Some(value) => value.clone(),
                        None => Value::Null,
                    },
                );
            }
            if let Some(mode) = &update.default_thread_env_mode {
                payload.insert(
                    "defaultThreadEnvMode".to_owned(),
                    match mode {
                        Some(value) => Value::String(value.clone()),
                        None => Value::Null,
                    },
                );
            }
            if let Some(value) = update.auto_pull {
                payload.insert("autoPull".to_owned(), Value::Bool(value));
            }
            if let Some(path) = &update.favicon_path {
                payload.insert(
                    "faviconPath".to_owned(),
                    match path {
                        Some(value) => Value::String(value.clone()),
                        None => Value::Null,
                    },
                );
            }
            if let Some(icon) = &update.project_icon {
                payload.insert(
                    "projectIcon".to_owned(),
                    match icon {
                        Some(value) => icon_value(value),
                        None => Value::Null,
                    },
                );
            }
            if let Some(scripts) = &update.scripts {
                payload.insert("scripts".to_owned(), scripts_value(scripts));
            }
            if let Some(folders) = &update.tracked_folders {
                payload.insert("trackedFolders".to_owned(), tracked_folders_value(folders));
            }
            if let Some(pinned) = update.pinned {
                payload.insert(
                    "pinnedAt".to_owned(),
                    if pinned {
                        Value::String(
                            project
                                .pinned_at
                                .clone()
                                .unwrap_or_else(|| occurred_at.to_owned()),
                        )
                    } else {
                        Value::Null
                    },
                );
            }
            if let Some(archived) = update.archived {
                payload.insert(
                    "archivedAt".to_owned(),
                    if archived {
                        Value::String(
                            project
                                .archived_at
                                .clone()
                                .unwrap_or_else(|| occurred_at.to_owned()),
                        )
                    } else {
                        Value::Null
                    },
                );
            }
            payload.insert(
                "updatedAt".to_owned(),
                Value::String(occurred_at.to_owned()),
            );
            Ok(base_event(
                command,
                event_id,
                occurred_at,
                "project.meta-updated",
                payload,
            ))
        }
        ProjectCommand::Delete(delete) => {
            if active_project.is_none() {
                return Err(missing_project(command));
            }
            let mut payload = Map::new();
            payload.insert(
                "projectId".to_owned(),
                Value::String(delete.project_id.clone()),
            );
            payload.insert(
                "deletedAt".to_owned(),
                Value::String(occurred_at.to_owned()),
            );
            Ok(base_event(
                command,
                event_id,
                occurred_at,
                "project.deleted",
                payload,
            ))
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    const NOW: &str = "2026-01-01T00:00:00.000Z";

    fn project_id() -> ProjectId {
        "project-scripts".to_owned()
    }

    fn row() -> ProjectRow {
        ProjectRow {
            project_id: project_id(),
            title: "Scripts".to_owned(),
            workspace_root: "/tmp/scripts".to_owned(),
            default_model_selection: None,
            default_thread_env_mode: None,
            has_custom_title: false,
            auto_pull: false,
            favicon_path: None,
            project_icon: None,
            scripts: Vec::new(),
            tracked_folders: Vec::new(),
            pinned_at: None,
            archived_at: None,
            created_at: NOW.to_owned(),
            updated_at: NOW.to_owned(),
            deleted_at: None,
        }
    }

    fn script(id: &str) -> ProjectScript {
        ProjectScript {
            id: id.to_owned(),
            name: "Install dependencies".to_owned(),
            command: "vp i".to_owned(),
            icon: "configure".to_owned(),
            run_on_worktree_create: false,
            run_on_settle: None,
            stop_on_settle: None,
            r#async: None,
            preview_url: None,
            auto_open_preview: None,
        }
    }

    fn plan(
        command: ProjectCommand,
        project: Option<ProjectRow>,
        workspace_owner: Option<ProjectRow>,
    ) -> Result<UnsequencedProjectEvent, ProjectCommandRejection> {
        plan_project_command(
            &command,
            &ProjectCommandState {
                project,
                workspace_owner,
            },
            "event:planned",
            NOW,
        )
    }

    fn payload_of(
        result: Result<UnsequencedProjectEvent, ProjectCommandRejection>,
    ) -> Map<String, Value> {
        result.expect("expected success").payload
    }

    fn failure_of(
        result: Result<UnsequencedProjectEvent, ProjectCommandRejection>,
    ) -> ProjectCommandRejection {
        result.expect_err("expected failure")
    }

    #[test]
    fn keeps_legacy_scripts_editable_and_removable_while_rejecting_new_invalid_ones() {
        let legacy = script("install-javascript-dependencies");
        let with_legacy = |scripts: Vec<ProjectScript>| {
            let mut project = row();
            project.scripts = vec![legacy.clone()];
            plan(
                ProjectCommand::MetaUpdate(ProjectMetaUpdateCommand {
                    command_id: "cmd-repair-script".to_owned(),
                    project_id: project_id(),
                    scripts: Some(scripts),
                    ..ProjectMetaUpdateCommand::default()
                }),
                Some(project),
                None,
            )
        };
        let mut edited = legacy.clone();
        edited.command = "vp install".to_owned();
        for scripts in [vec![edited.clone(), script("lint")], Vec::new()] {
            assert_eq!(
                payload_of(with_legacy(scripts.clone())).get("scripts"),
                Some(&scripts_value(&scripts))
            );
        }
        assert_eq!(
            failure_of(with_legacy(vec![
                legacy.clone(),
                script("another.invalid.id")
            ]))
            .tag(),
            "ProjectCommandInvariantError"
        );
    }

    #[test]
    fn keeps_the_first_pin_and_archive_time_and_clears_both_on_undo() {
        let earlier = "2025-12-01T00:00:00.000Z";
        let update = |project: ProjectRow, pinned: Option<bool>, archived: Option<bool>| {
            payload_of(plan(
                ProjectCommand::MetaUpdate(ProjectMetaUpdateCommand {
                    command_id: "cmd-organize".to_owned(),
                    project_id: project_id(),
                    pinned,
                    archived,
                    ..ProjectMetaUpdateCommand::default()
                }),
                Some(project),
                None,
            ))
        };
        let organized = row();
        let payload = update(organized.clone(), Some(true), Some(true));
        assert_eq!(
            payload.get("pinnedAt"),
            Some(&Value::String(NOW.to_owned()))
        );
        assert_eq!(
            payload.get("archivedAt"),
            Some(&Value::String(NOW.to_owned()))
        );
        let mut organized = row();
        organized.pinned_at = Some(earlier.to_owned());
        organized.archived_at = Some(earlier.to_owned());
        let payload = update(organized.clone(), Some(true), Some(true));
        assert_eq!(
            payload.get("pinnedAt"),
            Some(&Value::String(earlier.to_owned()))
        );
        assert_eq!(
            payload.get("archivedAt"),
            Some(&Value::String(earlier.to_owned()))
        );
        let payload = update(organized.clone(), Some(false), Some(false));
        assert_eq!(payload.get("pinnedAt"), Some(&Value::Null));
        assert_eq!(payload.get("archivedAt"), Some(&Value::Null));
        let payload = update(organized, None, None);
        assert!(!payload.contains_key("pinnedAt"));
        assert!(!payload.contains_key("archivedAt"));
    }

    #[test]
    fn records_tracked_folders_on_create_and_replaces_them_on_update() {
        let tracked_folders = vec![ProjectTrackedFolder {
            path: "/tmp/shared".to_owned(),
            name: "Shared".to_owned(),
            discovered: None,
        }];
        let create = |folders: Option<Vec<ProjectTrackedFolder>>| {
            payload_of(plan(
                ProjectCommand::Create(ProjectCreateCommand {
                    command_id: "cmd-create-tracked".to_owned(),
                    project_id: project_id(),
                    title: "Tracked".to_owned(),
                    workspace_root: "/tmp/scripts".to_owned(),
                    tracked_folders: folders,
                    ..ProjectCreateCommand::default()
                }),
                None,
                None,
            ))
        };
        let update = |folders: Option<Vec<ProjectTrackedFolder>>| {
            let mut project = row();
            project.tracked_folders = folders.clone().unwrap_or_default();
            payload_of(plan(
                ProjectCommand::MetaUpdate(ProjectMetaUpdateCommand {
                    command_id: "cmd-update-tracked".to_owned(),
                    project_id: project_id(),
                    tracked_folders: folders,
                    ..ProjectMetaUpdateCommand::default()
                }),
                Some(project),
                None,
            ))
        };
        assert_eq!(
            create(Some(tracked_folders.clone())).get("trackedFolders"),
            Some(&tracked_folders_value(&tracked_folders))
        );
        assert!(!create(None).contains_key("trackedFolders"));
        assert_eq!(
            update(Some(Vec::new())).get("trackedFolders"),
            Some(&json!([]))
        );
        assert!(!update(None).contains_key("trackedFolders"));
    }

    #[test]
    fn rejects_a_workspace_root_held_by_another_active_project() {
        let mut owner = row();
        owner.project_id = "project-existing".to_owned();
        owner.workspace_root = "/tmp/project".to_owned();
        let create = failure_of(plan(
            ProjectCommand::Create(ProjectCreateCommand {
                command_id: "cmd-duplicate-root".to_owned(),
                project_id: "project-duplicate-root".to_owned(),
                title: "Duplicate".to_owned(),
                workspace_root: "/tmp/project".to_owned(),
                ..ProjectCreateCommand::default()
            }),
            None,
            Some(owner.clone()),
        ));
        assert_eq!(create.tag(), "ProjectWorkspaceConflictError");
        assert_eq!(
            create.message(),
            "Active project 'project-existing' already exists for workspace root '/tmp/project'."
        );
        let moved = failure_of(plan(
            ProjectCommand::MetaUpdate(ProjectMetaUpdateCommand {
                command_id: "cmd-move-root".to_owned(),
                project_id: project_id(),
                workspace_root: Some("/tmp/project".to_owned()),
                ..ProjectMetaUpdateCommand::default()
            }),
            Some(row()),
            Some(owner),
        ));
        assert_eq!(moved.tag(), "ProjectWorkspaceConflictError");
    }

    #[test]
    fn requires_the_project_to_exist_and_to_be_absent_on_create() {
        let create = ProjectCommand::Create(ProjectCreateCommand {
            command_id: "cmd-create-twice".to_owned(),
            project_id: project_id(),
            title: "Twice".to_owned(),
            workspace_root: "/tmp/twice".to_owned(),
            ..ProjectCreateCommand::default()
        });
        assert!(
            failure_of(plan(create.clone(), Some(row()), None))
                .message()
                .contains("cannot be created twice")
        );
        let mut deleted = row();
        deleted.deleted_at = Some(NOW.to_owned());
        assert!(
            failure_of(plan(create, Some(deleted.clone()), None))
                .message()
                .contains("cannot be created twice")
        );
        let commands = [
            ProjectCommand::MetaUpdate(ProjectMetaUpdateCommand {
                command_id: "cmd-missing".to_owned(),
                project_id: project_id(),
                ..ProjectMetaUpdateCommand::default()
            }),
            ProjectCommand::Delete(ProjectDeleteCommand {
                command_id: "cmd-missing".to_owned(),
                project_id: project_id(),
            }),
        ];
        for command in commands {
            for project in [None, Some(deleted.clone())] {
                assert_eq!(
                    failure_of(plan(command.clone(), project, None)).tag(),
                    "ProjectCommandMissingProjectError"
                );
            }
        }
    }
}

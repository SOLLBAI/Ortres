//! The words of the workflow canvas and its designer, as the web app has them.

pub const REMOVE_LINK: &str = "Remove link from {source} to {target}";
pub const ON_FAILURE: &str = "failure";
pub const ON_SUCCESS: &str = "success";
pub const ON_APPROVAL: &str = "approval";
pub const MAX: &str = "max {count}";
pub const SOURCE: &str = "source";
pub const NO_SPECIALIZATION: &str = "No specialization yet.";
pub const BACKUP: &str = "Backup";
pub const INSPECT: &str = "Inspect {agent}";
pub const CONFIGURE: &str = "Configure {agent}";
pub const CONNECT_FROM: &str = "Connect from {agent}";
pub const COLLAPSED: &str = "{count} agents · collapsed";
pub const HOW_TO: &str = "Drag to select · Space or middle-drag to pan · Wheel or pinch to zoom";

pub const NO_WORKFLOW: &str = "No workflow yet";
pub const DESIGN_ONE: &str = "Design a workflow to connect this team's agents.";
pub const READ_ONLY: &str = "Read-only";
pub const PAUSED: &str = "Running: editing is paused";
pub const CONNECT_AGENTS: &str = "Connect agents";
pub const FIT_WORKFLOW: &str = "Fit workflow";
pub const CANNOT_EDIT: &str = "This workflow cannot be edited in this session.";
pub const DESIGN: &str = "Design workflow";
pub const ZOOM_OUT: &str = "Zoom out";
pub const ZOOM_IN: &str = "Zoom in";

pub const TITLE: &str = "Design workflow · {team}";
pub const VIEW_TITLE: &str = "Workflow · {team}";
pub const DESIGNER: &str = "Designer";
pub const MERMAID: &str = "Mermaid";
pub const CONNECT: &str = "Connect";
pub const UNLINK: &str = "Unlink";
pub const DEPENDENCIES: &str = "Dependencies";
pub const HIDE_PANEL: &str = "Hide agent panel";
pub const SHOW_PANEL: &str = "Show agent panel";
pub const FIT: &str = "Fit";
pub const DRAG_TO_LINK: &str = "Drag from one agent to another to link them.";
pub const DRAG_TO_MOVE: &str = "Drag to move · click a link to remove it";
pub const UNSAVED: &str = "You have unsaved changes to the workflow.";
pub const NO_CHANGES: &str = "No changes yet.";
pub const CANCEL: &str = "Cancel";
pub const SAVE: &str = "Save";
pub const DISCARD_TITLE: &str = "Discard your workflow changes?";
pub const SAVE_TITLE: &str = "Save your workflow changes?";
pub const DISCARD_DETAIL: &str = "The links, layout and members you changed in {team} since opening the designer go back to how they were. This can't be undone.";
pub const SAVE_DETAIL: &str = "You changed the workflow of {team}. Save keeps the changes; Discard puts it back to how it was when you opened the designer.";
pub const KEEP_EDITING: &str = "Keep editing";
pub const DISCARD: &str = "Discard changes";
pub const AGENT_INSTRUCTIONS: &str = "Agent instructions";
pub const CLOSE: &str = "Close";
pub const NAME: &str = "Name";
pub const ROLE: &str = "Role";
pub const NO_ROLE: &str = "No role yet";
pub const PROMPT: &str = "System prompt";
pub const PROMPT_EXAMPLE: &str = "What this agent owns, how it works, and what it hands back. The manager can also write this for you.";

pub const CODE: &str = "Mermaid code";
pub const ASK_MANAGER: &str = "Ask manager to design";
pub const RESET: &str = "Reset to the current workflow";
pub const COPY: &str = "Copy Mermaid code";
pub const COUNTS: &str =
    "{matched} existing agents · {created} new · {links} links · {prompts} prompts";
pub const NEW_MEMBERS: &str = "New members (no role yet): {names}";
pub const SKIPPED: &str = "Skipped lines: {lines}";
pub const ARROWS: &str = "Arrows: --> delegates, -.-> depends on, ==> returns a result, --- talks to. Add |success|, |failure| or |approval| on an arrow for a condition and \"max 3\" to cap a loop. \"%% prompt Node: …\" sets that agent's system prompt. Applying replaces the team's links.";
pub const PREVIEW: &str = "Preview";
pub const APPLY: &str = "Apply to workflow";
pub const APPLIED: &str = "Applied";
pub const APPLIED_DETAIL: &str = "Applied to the workflow draft ({prompts} prompts). Press Save to keep it, or Cancel to undo it.";
pub const WRITE_ONE: &str = "Write a flowchart to see it here.";

pub const CHECKS_PASSED: &str = "Workflow checks passed.";
pub const LOOP: &str = "Loop with no limit: {who}. Add a cap on one link, e.g. |failure max 3|, or it could repeat forever.";
pub const TOO_DEEP: &str = "{depth} levels below the manager (suggested ≤ {limit}): {who}. Group levels into sub-teams with their own lead.";
pub const TOO_MANY: &str =
    "{who} manages {reports} agents directly (suggested ≤ {limit}). Split them under a few leads.";
pub const UNREACHABLE: &str = "The manager cannot reach: {who}. Link them to someone in the team.";
pub const ISOLATED: &str = "Not connected to anyone: {who}.";
pub const NO_HARNESS: &str = "No harness set: {who}.";

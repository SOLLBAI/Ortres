//! Settings → Projects copy strings, verbatim from the web project settings components.

pub const PROJECT: &str = "Project";
pub const CHOOSE_PROJECT: &str =
    "Choose a project to manage its name, icon, checkouts and actions.";
pub const NAME: &str = "Name";
pub const NAME_DESCRIPTION: &str =
    "The shared name for this project group in the sidebar and thread lists.";
pub const PROJECT_NAME: &str = "Project name";
pub const RESET_NAME: &str = "Reset project name to default";
pub const EMPTY_TITLE: &str = "Project title cannot be empty";
pub const CANNOT_CHANGE: &str = "This connection cannot change this project.";
pub const PROJECT_ICON: &str = "Project icon";
pub const RESET_ICON: &str = "Reset project icon to default";
pub const AUTOMATIC: &str = "Automatic";
pub const CHOOSE_ICON: &str = "Choose icon";
pub const PIN: &str = "Pin";
pub const PINNED_DESCRIPTION: &str = "Pinned projects come first in project pickers.";
pub const PIN_PROJECT: &str = "Pin project";
pub const ARCHIVE: &str = "Archive";
pub const UNARCHIVE: &str = "Unarchive";
pub const ARCHIVE_DESCRIPTION: &str =
    "Hides the project from project pickers. Threads and files are kept.";
pub const ARCHIVED_DESCRIPTION: &str = "Hidden from project pickers. Threads and files are kept.";
pub const NEW_THREADS: &str = "New threads";
pub const MODEL: &str = "Model";
pub const MODEL_DESCRIPTION: &str = "Model for new threads in this project.";
pub const RESET_MODEL: &str = "Reset default model to default";
pub const WORKSPACE: &str = "Workspace";
pub const WORKSPACE_DESCRIPTION: &str = "Where new threads in this project start.";
pub const DEFAULT_WORKSPACE: &str = "Default workspace";
pub const CURRENT_CHECKOUT: &str = "Current checkout";
pub const NEW_WORKTREE: &str = "New worktree";
pub const ACTIONS: &str = "Actions";
pub const ACTIONS_DESCRIPTION: &str =
    "Commands that run in this project's checkout or its worktree, with optional shortcuts.";
pub const ADD_ACTION: &str = "Add action";
pub const EDIT: &str = "Edit";
pub const IMPORT_FROM: &str = "Import from t3.json";
pub const REPOSITORIES: &str = "Repositories";
pub const ADD_FOLDER: &str = "Add folder";
pub const TRACK_DESCRIPTION: &str =
    "Track a repository or folder anywhere on this project's machine.";
pub const FOLDER_PATH: &str = "Folder path";
pub const FOLDER_PLACEHOLDER: &str = "/path/to/repository";
pub const NO_FOLDERS: &str = "Repositories inside this folder are part of the project as soon as they are there. Add a folder to bring in one from somewhere else.";
pub const REMOVE: &str = "Remove";
pub const REMOVE_FROM_PROJECT: &str = "Remove {name} from the project";
pub const DANGER: &str = "Danger";
pub const REMOVE_PROJECT: &str = "Remove project";
pub const REMOVE_DESCRIPTION: &str =
    "Deletes the project entry and its threads. Files on disk are not touched.";
pub const THREADS_ARE_DELETED: &str =
    "Those threads and any archived threads are deleted from Ortres. Provider sessions are kept.";
pub const ARCHIVED_ARE_DELETED: &str =
    "Any archived threads are deleted from Ortres. Provider sessions are kept.";
pub const FILES_ARE_KEPT: &str = "This removes only the project entries, not the files on disk.";
pub const CHOOSE_PROJECT_ICON: &str = "Choose project icon";
pub const ICON_KINDS: &str = "Choose an icon, emoji, or monogram.";
pub const EMOJI: &str = "Emoji";
pub const MONOGRAM: &str = "Monogram";
pub const ICON_TYPE: &str = "Icon type";
pub const COLOR: &str = "Color";
pub const LETTERS: &str = "Letters";
pub const LETTERS_HELP: &str = "One or two letters or numbers.";
pub const CUSTOM_EMOJI: &str = "Custom emoji";
pub const EMOJI_PLACEHOLDER: &str = "Paste an emoji";
pub const SAVE_ICON: &str = "Save icon";
pub const CANCEL: &str = "Cancel";
pub const NO_PROJECT: &str = "No project";
pub const ADD_PROJECT: &str = "Add a project from the sidebar to configure it here.";
pub const FAILED_RENAME: &str = "Failed to rename project";
pub const FAILED_ICON: &str = "Failed to update project icon";
pub const FAILED_PIN: &str = "Failed to pin project";
pub const FAILED_UNPIN: &str = "Failed to unpin project";
pub const FAILED_ARCHIVE: &str = "Failed to archive project";
pub const FAILED_UNARCHIVE: &str = "Failed to unarchive project";
pub const FAILED_ADD_FOLDER: &str = "Failed to add folder";
pub const FAILED_REMOVE_FOLDER: &str = "Failed to remove folder";
pub const FAILED_REMOVE: &str = "Failed to remove project";
pub const NOT_SAVED: &str = "Could not save the settings";
pub const WORKTREE_LAYOUT: &str = "Worktree layout";
pub const LAYOUT_ABOUT: &str = "This project's t3.json sets up worktree threads with its own commands. They run on this environment's machine with your permissions, and only as approved here: a command whose text changes needs approval again.";
pub const LAYOUT_FAILED: &str = "Could not load the worktree layout commands";
pub const RETRY: &str = "Retry";
pub const CREATE_COMMAND: &str = "Create command";
pub const REMOVE_COMMAND: &str = "Remove command";
pub const CREATE_COMMAND_ABOUT: &str =
    "Runs when a worktree thread starts, and when its folder is restored";
pub const REMOVE_COMMAND_ABOUT: &str = "Runs when a thread's worktree is removed";
pub const APPROVED: &str = "Approved";
pub const NEEDS_APPROVAL: &str = "Needs approval";
pub const APPROVE: &str = "Approve";
pub const REVOKE: &str = "Revoke";
pub const APPROVE_FAILED: &str = "Could not approve the command";
pub const REVOKE_FAILED: &str = "Could not revoke the approval";
pub const CANNOT_APPROVE: &str =
    "This connection cannot approve commands. Use a client that can use the terminal.";

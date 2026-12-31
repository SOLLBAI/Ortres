//! Copy of the environments page from `ConnectionsSettings.tsx` and the files it shows.

pub const ENVIRONMENTS: &str = "Environments";
pub const LINKED: &str = "Linked environments";
pub const LOAD_BALANCING: &str = "Load balancing";

pub const OFF: &str = "Off";
pub const CONNECTED: &str = "Connected";
pub const CONNECTING: &str = "Connecting";
pub const NOT_CONNECTED: &str = "Not connected";
pub const OFFLINE: &str = "Offline";
pub const SWITCH_OFF: &str = "Switch off";
pub const SWITCH_ON: &str = "Switch on";
pub const ROUTES: &str = "Routes";
pub const HIDE_ROUTES: &str = "Hide routes";
pub const IN_USE: &str = "In use";
pub const PERMISSIONS: &str = "Permissions";
pub const PERMISSIONS_NOTE: &str =
    "These permissions apply to your active route. Other routes may have different permissions.";
pub const ALLOWED: &str = "Allowed";
pub const NOT_GRANTED: &str = "Not granted";
pub const PERMISSIONS_OFFLINE: &str =
    "Connect to this environment to view this session’s permissions.";
pub const PERMISSIONS_REJECTED: &str =
    "This environment did not accept your session. Reconnect to try again.";
pub const PERMISSIONS_FAILED: &str = "Could not verify your permissions.";
pub const PERMISSIONS_CHECKING: &str = "Checking permissions…";
pub const ICON: &str = "Icon";
pub const DETECTED: &str = "detected";
pub const DEFAULT: &str = "default";
pub const ICON_OFFLINE: &str = "Connect to this environment to change its icon.";
pub const ICON_REFUSED: &str = "Your session on this environment cannot change its settings.";
pub const ICON_FAILED: &str = "Could not change the icon";
pub const COPY_MCP_URL: &str = "Copy MCP URL";
pub const MCP_URL_COPIED: &str = "MCP URL copied";
pub const REMOVE_MENU: &str = "Remove from this device…";
pub const REMOVE_NOTE: &str = "This forgets its pairing, credentials, and cached threads here. Switch it off instead to keep it saved.";
pub const CONFIRM: &str = "Confirm";
pub const CANCEL: &str = "Cancel";
pub const REMOVE_FAILED: &str = "Could not remove backend";
pub const ON_FAILED: &str = "Could not switch backend on";
pub const OFF_FAILED: &str = "Could not switch backend off";

pub const ADD: &str = "Add environment";
pub const ADD_TITLE: &str = "Add Environment";
pub const ADD_DESCRIPTION: &str = "Pair another environment to this client.";
pub const REMOTE_LINK: &str = "Remote link";
pub const REMOTE_LINK_NOTE: &str = "Enter a backend host and pairing code.";
pub const HOST: &str = "Host";
pub const HOST_HINT: &str = "backend.example.com";
pub const PAIRING_CODE: &str = "Pairing code";
pub const PAIRING_CODE_HINT: &str = "PAIRCODE";
pub const PASTE_NOTE: &str = "Paste a full pairing URL here to fill both fields automatically.";
pub const ADDING: &str = "Adding…";
pub const ADD_FAILED: &str = "Could not add backend";
pub const ADDED: &str = "Backend added";
pub const ADDED_NOTE: &str = "The environment is saved and will reconnect on app startup.";
pub const ENTER_HOST: &str = "Enter a backend host.";
pub const ENTER_CODE: &str = "Enter a pairing code.";
pub const NEEDS_ENCRYPTION: &str = "This link asks for a verified, encrypted connection, which this app cannot make yet. Open it in the web app.";

pub const LINK: &str = "Link";
pub const LINKING: &str = "Linking…";
pub const LINKS_LOADING: &str = "Loading linked environments…";
pub const LINKS_FAILED: &str = "Could not load linked environments";
pub const NO_LINKS: &str = "No linked environments";
pub const NO_LINKS_NOTE: &str = "Link another machine running Ortres, such as a VPS, so agents here can launch and drive threads there.";
pub const FORGET: &str = "Forget";
pub const FORGETTING: &str = "Forgetting…";
pub const FORGET_FAILED: &str = "Could not forget the link";
pub const LINK_FAILED: &str = "Could not link the environment";
pub const LINK_DESCRIPTION: &str = "Agents here can then launch, message and wait on threads there. It appears under Authorized clients in that environment's Sharing & access, where it can be revoked.";
pub const MACHINE: &str = "Machine";
pub const CHOOSE_MACHINE: &str = "Choose a machine";
pub const ANOTHER_ADDRESS: &str = "Another address…";
pub const ALREADY_LINKED: &str =
    "Already linked. Linking again renews it with the access you pick.";
pub const ADDRESS: &str = "Address";
pub const ADDRESS_HINT: &str = "https://box.example.ts.net";
pub const CHECK_ADDRESS: &str = "Check this address";
pub const CODE_HINT: &str = "Paste the code";
pub const CODE_FROM_THERE: &str = "From Sharing & access there, or t3 pair";
pub const NO_CODE: &str =
    "Could not get a pairing code from there. Paste a code from there instead.";
pub const ACCESS_QUESTION: &str = "What agents here may do there";
pub const ACCESS_NOTE: &str = "An agent never gets more access there than its own mode here. Below full access, it can change only threads this link started, not that machine's own threads, projects or settings.";
pub const EXPIRED: &str = "Expired. Link it again with a new pairing code.";
pub const NOT_ANSWERING: &str = "Not answering right now.";
pub const REACHABLE: &str = "Reachable";

pub const BALANCE_LABEL: &str = "Automatically balance load";
pub const BALANCE_NOTE: &str = "New threads in shared projects start on the machine with the most free CPU and memory, weighted by each machine's preference.";
pub const BALANCE_FAILED: &str = "Could not save the settings";
pub const THIS_MACHINE: &str = "This machine";

/// The access levels of a link: value, name and what it means.
pub const ACCESS: [(&str, &str, &str); 5] = [
    (
        "read-only",
        "Read only",
        "Read projects and threads. Cannot start, message or change anything.",
    ),
    (
        "approval-required",
        "Supervised",
        "Ask before commands and file changes.",
    ),
    (
        "auto-accept-edits",
        "Auto-accept edits",
        "Auto-approve edits, ask before other actions.",
    ),
    (
        "auto",
        "Auto",
        "Supported providers approve routine actions; others still ask.",
    ),
    (
        "full-access",
        "Full access",
        "Allow commands and edits without prompts.",
    ),
];

pub const WEIGHTS: [(&str, &str); 4] = [
    ("100", "Prefer"),
    ("50", "Normal"),
    ("25", "Less often"),
    ("0", "Manual only"),
];

/// `AUTH_SCOPE_OPTIONS`
pub const SCOPES: [(&str, &str); 17] = [
    ("orchestration:read", "View environment"),
    ("orchestration:operate", "Operate tasks"),
    ("settings:write", "Change environment settings"),
    ("providers:manage", "Manage providers"),
    ("environment:maintain", "Maintain environment"),
    ("preview:operate", "Control previews"),
    ("diagnostics:read", "View diagnostics and usage"),
    ("terminal:read", "View terminals"),
    ("terminal:operate", "Use terminals"),
    ("source-control:write", "Change source control"),
    ("filesystem:read", "Read files"),
    ("filesystem:write", "Write files"),
    ("access:read", "View access"),
    ("access:write", "Manage access"),
    ("relay:read", "View relay"),
    ("relay:write", "Manage relay"),
    ("relay:configure", "Configure relay (admin)"),
];

pub fn reconnecting(error: &str) -> String {
    format!("Reconnecting: {error}")
}

pub fn connection_failed(error: &str) -> String {
    format!("Connection failed: {error}")
}

pub fn more_actions(label: &str) -> String {
    format!("More actions for {label}")
}

pub fn remove_question(label: &str) -> String {
    format!("Remove {label} from this device?")
}

pub fn mcp_url_note(url: &str) -> String {
    format!("Add it to an agent, e.g. claude mcp add --transport http t3 {url}")
}

pub fn expires_in(days: i64) -> String {
    let unit = if days == 1 { "day" } else { "days" };
    format!("Expires in {days} {unit}. Link it again to renew.")
}

pub fn forget_question(label: &str) -> String {
    format!(
        "Forget {label}? Agents here stop working there, and their session on {label} ends too if it answers."
    )
}

pub fn did_not_answer(label: &str) -> String {
    format!("{label} did not answer")
}

pub fn revoke_there(label: &str) -> String {
    format!("Revoke \"Ortres · …\" in {label}'s Sharing & access to end the session there too.")
}

pub fn linked(label: &str) -> String {
    format!("Linked {label}")
}

pub fn link_title(source: &str, target: Option<&str>) -> String {
    match target {
        Some(target) => format!("Link {source} to {target}"),
        None => format!("Link {source} to another machine"),
    }
}

pub fn no_address(label: &str) -> String {
    format!(
        "This app has no address for {label} that another machine can reach. Enter its https or Tailscale address."
    )
}

pub fn unconfirmed(destination: &str) -> String {
    format!(
        "This app cannot confirm it is one of your machines. The pairing code you paste is sent there. {destination}"
    )
}

pub fn create_link_there(label: &str) -> String {
    format!(
        "Create a link on {label}: Settings → Sharing & access → Authorized clients → Create link, then paste its code here."
    )
}

pub fn load_preference(label: &str) -> String {
    format!("{label} load preference")
}

pub const UNSUPPORTED: &str = "Client not supported";
pub const DEVICE_OFFLINE: &str = "This device is offline";
pub const GO_ONLINE: &str = "Connect this device to the internet. Ortres reconnects on its own.";
pub const THIS_DEVICE: &str = "This device";
pub const FAILED: &str = "Failed";
pub const NOT_CHECKED: &str = "Not checked";
pub const DETAILS: &str = "Details";
pub const WHAT_TO_TRY: &str = "What to try";
pub const RETRY_NOW: &str = "Retry now";
pub const COPY_DIAGNOSTICS: &str = "Copy diagnostics";

pub fn ortres_on(host: &str) -> String {
    format!("Ortres on {host}")
}

pub fn not_accepted(host: &str) -> String {
    format!("Ortres on {host} did not accept this device")
}

pub fn did_not_respond(host: &str) -> String {
    format!("Ortres on {host} did not answer")
}

pub fn pair_again(host: &str) -> String {
    format!(
        "This device's sign-in to {host} expired or was revoked. Pair it again with a new pairing link from {host}."
    )
}

pub fn make_sure_it_runs(host: &str) -> Vec<String> {
    vec![
        format!("Make sure Ortres is running on {host}."),
        "Retry. If it keeps failing, copy the diagnostics.".to_owned(),
    ]
}

pub fn waits_for_approval(host: &str) -> String {
    format!("{host} is waiting for someone to approve this device")
}

pub fn approve_there(host: &str) -> Vec<String> {
    vec![
        format!(
            "On a device already connected to {host}, open Settings > Sharing & access and approve this device."
        ),
        format!("Or run `t3 auth connect-device approve <code>` on {host}."),
    ]
}

pub const SHOW_AS: &str = "Show environments as";
pub const MAP: &str = "Map";
pub const LIST: &str = "List";

pub fn attempt(count: u32) -> String {
    format!("attempt {count}")
}

pub const COULD_NOT_LINK: &str = "Could not link";
pub const ANOTHER_ANSWERED: &str = "Another environment answered";
pub const UNREACHABLE: &str = "Unreachable";
pub const CODE_REFUSED: &str = "Pairing code refused";
pub const NO_CODE_THERE: &str = "Could not get a pairing code there";
pub const LINKED_ONE: &str = "Linked";
pub const LINKED_BOTH: &str = "Linked both ways";
pub const LINKED_ONE_WAY: &str = "Linked one way";
pub const NOT_KNOWN: &str = "Not known yet whether it is linked";
pub const ALREADY: &str = "Already linked";
pub const NOT_REACHED: &str = "This app is not connected to it";
pub const NO_CODES: &str = "Your session there cannot create pairing codes";
pub const NO_ADDRESS: &str = "No address another machine can reach";
pub const NONE_CONNECTED: &str = "This app is not connected to any of the machines you picked.";
pub const NO_OTHER_MACHINES: &str =
    "This app knows no other machines. Add them under Environments first.";
pub const MACHINES: &str = "Machines";
pub const SELECT_ALL: &str = "Select all";
pub const SELECT_NONE: &str = "Select none";
pub const DONE: &str = "Done";
pub const LINK_SEVERAL: &str = "Link several…";
pub const LINK_SEVERAL_DESCRIPTION: &str = "Agents here can then launch, message and wait on threads on each machine you pick. Each appears under Authorized clients in that machine's Sharing & access, where it can be revoked.";

/// `{count} {one}` or `{count} {other}`.
pub fn plural(count: usize, one: &str, other: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { other })
}

pub fn link_several_title(source: &str) -> String {
    format!("Link several machines from {source}")
}

pub fn link_machines(count: usize) -> String {
    format!("Link {}", plural(count, "machine", "machines"))
}

pub fn linked_of(linked: usize, total: usize) -> String {
    if linked == total {
        format!("Linked {}.", plural(linked, "machine", "machines"))
    } else {
        format!(
            "Linked {linked} of {total}. The ones that failed stay selected, so you can try them again."
        )
    }
}

pub fn no_way_back(count: usize) -> String {
    format!(
        "{} could not link back.",
        plural(count, "machine", "machines")
    )
}

pub fn stays_one_way(count: usize) -> String {
    plural(count, "machine stays one-way.", "machines stay one-way.")
}

pub fn not_listed(count: usize) -> String {
    plural(
        count,
        "machine needs a pairing code, so it is not listed.",
        "machines need a pairing code, so they are not listed.",
    )
}

pub fn could_not_link_back(reason: &str) -> String {
    format!("Could not link back: {reason}")
}

pub fn each_back_to(source: &str) -> String {
    format!("Also link each machine back to {source}")
}

pub fn agents_there_too(source: &str) -> String {
    format!("Agents there can then work on {source} too.")
}

pub fn also_back(target: &str, source: &str) -> String {
    format!("Also link {target} back to {source}")
}

pub fn agents_back(target: &str, source: &str) -> String {
    format!("Agents on {target} can then work on {source} too.")
}

pub fn linked_both(source: &str, target: &str) -> String {
    format!("Linked {source} and {target} both ways")
}

pub fn back_failed(source: &str, target: &str) -> String {
    format!("Could not link {target} back to {source}")
}

pub fn code_through(via: &str, target: &str) -> String {
    format!(
        "{via} links to {target} at full access, so it gets the pairing code. No code to paste."
    )
}

pub fn no_code_through(via: &str) -> String {
    format!(
        "{via} could not get a pairing code there. Enter its address and a pairing code from it instead."
    )
}

pub fn back_links_off(target: &str) -> String {
    format!("{target} cannot link back: Linked environments is off there.")
}

pub fn back_no_links(target: &str) -> String {
    format!("{target} cannot link back: your session there cannot create links.")
}

pub fn back_no_codes(source: &str, target: &str) -> String {
    format!("{target} cannot link back: your session on {source} cannot create pairing codes.")
}

pub fn back_no_address(source: &str, target: &str) -> String {
    format!("{target} cannot link back: this app has no address for {source} it can reach.")
}

pub const THIS_APP: &str = "This app";
pub const LOCAL_ENVIRONMENT: &str = "Local environment";
pub const LOCAL_ON_NOTE: &str =
    "Run agents on this computer. Turn off to use Ortres only with remote environments.";
pub const LOCAL_OFF_NOTE: &str = "Turned off. Agents only run in remote environments.";
pub const TURN_OFF_QUESTION: &str = "Turn off local environment?";
pub const TURN_ON_QUESTION: &str = "Turn on local environment?";
pub const TURN_OFF_NOTE: &str = "Ortres will restart without running a server on this computer. Any agents and terminals running here will stop, and other devices will no longer be able to connect to this computer. Your projects, history, and remote environments are unaffected.";
pub const TURN_ON_NOTE: &str =
    "Ortres will restart and start running a server on this computer again.";
pub const TURN_OFF: &str = "Restart and turn off";
pub const TURN_ON: &str = "Restart and turn on";
pub const LOCAL_FAILED: &str = "Couldn't change this setting.";
pub const THIS_DEVICE: &str = "This device";
pub const LAN: &str = "LAN";
pub const TAILSCALE_HTTPS: &str = "Tailscale HTTPS";
pub const TAILSCALE: &str = "Tailscale";
pub const VPN: &str = "VPN";
pub const SIGN_IN_REFUSED: &str = "Sign-in refused";
pub const SIGN_IN_REFUSED_NOTE: &str =
    "The host refused this device's sign-in. Pair this address again with Add route.";
pub const ADD_ROUTE: &str = "Add route";
pub const REMOVE_ROUTE: &str = "Remove route";
pub const ROUTE_ADDED: &str = "Route added";

pub fn remove_route_label(route: &str) -> String {
    format!("Remove {route} route")
}

pub fn remove_route_question(route: &str) -> String {
    format!("Remove {route} route?")
}

pub fn route_added_note(environment: &str) -> String {
    format!("{environment} now has another way to connect.")
}
pub const SHARING: &str = "Pull request sharing";
pub const SHARING_NOTE: &str = "Machines you trust here can read PR data through each other's source control access. Enable both machines. Read and act may use broader permissions than the machine that owns them. This applies only to this device.";
pub const SHARING_FAILED: &str = "Could not save pull request routing permission";
/// The values are those of `PullRequestRoutingPermission`.
pub const SHARING_CHOICES: [(&str, &str); 3] = [
    ("off", "Off"),
    ("read", "Read PRs"),
    ("read-write", "Read and act"),
];

pub fn sharing_label(environment: &str) -> String {
    format!("{environment} pull request routing")
}

pub fn read_and_act(machines: &str) -> String {
    format!("{machines} read and act")
}

pub fn read_prs(machines: &str) -> String {
    format!("{machines} read PRs")
}

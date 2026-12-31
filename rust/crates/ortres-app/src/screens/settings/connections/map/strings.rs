use super::super::strings::plural;

pub const NAME: &str = "Map of your machines";
pub const HOW_TO: &str = "Arrow keys move between machines. Enter opens a machine's details, with its routes and links. Space selects a machine for linking several at once. Plus and minus zoom, zero fits the map.";
pub const FIND: &str = "Find a machine";
pub const FIND_LABEL: &str = "Find a machine on the map";
pub const NO_MATCH: &str = "No machine by that name";
pub const CLEAR: &str = "Clear";
pub const HELP: &str = "How to use the map";
pub const HELP_SELECT: &str = "Select a machine to manage it.";
pub const HELP_DRAG: &str = "Drag a plus onto a machine to link them.";
pub const HELP_SEVERAL: &str = "Shift-click or Shift-drag to select several";
pub const HELP_ONE_HOP: &str = "A link reaches one machine and stops there.";
pub const ZOOM_OUT: &str = "Zoom out";
pub const ZOOM_IN: &str = "Zoom in";
pub const FIT: &str = "Fit the map to view";
pub const DISMISS: &str = "Dismiss";
pub const LINK_ONE: &str = "Link one with a code…";
pub const DROP: &str = "Drop on a machine to link";

pub const THIS_APP: &str = "This app";
pub const ENVIRONMENTS: &str = "Environments";
pub const LINKED_MACHINES: &str = "Linked machines";

pub const IN_USE: &str = "In use";
pub const TWO_WAY: &str = "Two-way";
pub const OFFLINE: &str = "Offline";
pub const CONNECTING: &str = "Connecting";
pub const NOT_IN_USE: &str = "Not in use";
pub const NOT_CONNECTED: &str = "Not connected";
pub const OFF: &str = "Off";
pub const SWITCHED_OFF: &str = "Switched off";
pub const NEED_UPDATE: &str = "Need an update";
pub const CONNECTED: &str = "Connected";
pub const DIALLING: &str = "Connecting…";
pub const RECONNECTING: &str = "Reconnecting…";
pub const WAITING: &str = "Waiting for approval";
pub const FAILED: &str = "Connection failed";
pub const LOADING: &str = "Loading links…";
pub const NOT_LOADED: &str = "Links could not be loaded";
pub const LINKS_OFF: &str = "Linked environments is off";
pub const NOT_READABLE: &str = "Links not readable from here";
pub const KNOWN_BY_LINK: &str = "Known only through a link";

pub const EXPIRED: &str = "Expired";
pub const FAILING: &str = "Failing";
pub const NOT_ANSWERING: &str = "Not answering";
pub const REACHABLE: &str = "Reachable";

pub const DETAILS: &str = "Details";
pub const EACH_LINE: &str = "Each line from here is a saved route to an environment.";
pub const TWO_LINKS: &str = "Two links, one each way.";
pub const LINKS_HIDDEN: &str = "Not connected, so its links are not shown.";
pub const LINKS_LOADING: &str = "Loading linked environments…";
pub const NO_LINKS: &str = "No links";
pub const COLLAPSE: &str = "Collapse";
pub const SHOW_ON_MAP: &str = "Show on map";
pub const FILTER: &str = "Filter by name";
pub const FILTER_LABEL: &str = "Filter these machines by name";
pub const RECONNECT: &str = "Reconnect";
pub const LINK_BACK: &str = "Link back…";
pub const ACCESS: &str = "Access";
pub const STATUS: &str = "Status";
pub const EXPIRES: &str = "Expires";
pub const ADDRESSES: &str = "Addresses";
pub const LINKED: &str = "Linked";
pub const LAST_REACHED: &str = "Last reached";

pub fn matches(count: usize) -> String {
    plural(count, "match", "matches")
}

pub fn selected(count: usize) -> String {
    format!("{count} selected")
}

pub fn from(source: &str) -> String {
    format!("From {source}")
}

pub fn expires_in(days: i64) -> String {
    let unit = if days == 1 { "day" } else { "days" };
    format!("Expires in {days} {unit}")
}

pub fn links_out(count: usize) -> String {
    if count == 0 {
        "No links out".to_owned()
    } else {
        plural(count, "link out", "links out")
    }
}

pub fn links_in(count: usize) -> String {
    plural(count, "link in", "links in")
}

pub fn machines(count: usize) -> String {
    plural(count, "machine", "machines")
}

pub fn environments(count: usize) -> String {
    plural(count, "environment", "environments")
}

pub fn answering(count: usize) -> String {
    if count == 0 {
        "None reachable".to_owned()
    } else {
        format!("{count} reachable")
    }
}

pub fn more(count: usize) -> String {
    format!("and {count} more")
}

pub fn need_codes(count: usize) -> String {
    plural(
        count,
        "machine needs a pairing code",
        "machines each need a pairing code",
    )
}

pub fn link_to_several(count: usize) -> String {
    format!("Link to {}", machines(count))
}

pub fn link_to(target: &str, renews: bool, needs_code: bool) -> String {
    let link = if renews { "Renew link to" } else { "Link to" };
    let code = if needs_code {
        " with a pairing code"
    } else {
        ""
    };
    format!("{link} {target}{code}")
}

pub fn link_from(label: &str) -> String {
    format!("Link {label} to another machine")
}

pub fn link_name(source: &str, target: &str, access: &str, health: &str) -> String {
    format!("Link from {source} to {target}: {access}, {health}")
}

pub fn two_way_name(source: &str, target: &str, access: &str, forward: &str, back: &str) -> String {
    format!(
        "Two-way link between {source} and {target}, {access}. {source} to {target}: {forward}. {target} to {source}: {back}"
    )
}

pub fn summary(machines: usize, links: Option<usize>) -> String {
    let machines = self::machines(machines);
    match links {
        None => machines,
        Some(0) => format!("{machines}, no links"),
        Some(links) => format!("{machines}, {}", plural(links, "link", "links")),
    }
}

pub fn need_attention(count: usize) -> String {
    plural(count, "needs attention", "need attention")
}

pub fn connected_of(connected: usize, total: usize) -> String {
    format!("{connected} of {total} connected")
}

pub fn shown_of(shown: usize, total: usize) -> String {
    format!("{shown} of {total}")
}

pub fn links_to(count: usize) -> String {
    if count == 0 {
        "Links to no one".to_owned()
    } else {
        format!("Links to {}", machines(count))
    }
}

pub fn linked_from(count: usize) -> String {
    if count == 0 {
        "No known machine links here".to_owned()
    } else {
        format!("Linked from {}", machines(count))
    }
}

pub fn turn_on_links(label: &str) -> String {
    format!("To link from {label}, turn on Linked environments in its Labs settings.")
}

pub fn may_not_read(label: &str) -> String {
    format!("This app may not read the links {label} holds.")
}

pub fn could_not_load(label: &str, error: &str) -> String {
    format!("Could not load the links {label} holds: {error}")
}

pub fn expires_on(date: &str) -> String {
    format!("Expires {date}")
}

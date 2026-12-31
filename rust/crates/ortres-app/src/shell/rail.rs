//! Activity rail destinations, copied from `apps/web/src/components/AppRail.tsx`
//! (F5, #4147). The shell renders the rail; this module owns the labels, order,
//! visibility and active rules so they can be tested without a window.

use gpui_kit::assets::IconName;

use super::route::Route;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RailSlot {
    Top,
    Bottom,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RailItem {
    pub id: &'static str,
    pub icon: IconName,
    pub label: &'static str,
    pub label_without_issues: Option<&'static str>,
    pub screen: Option<&'static str>,
    pub slot: RailSlot,
}

pub const RAIL_ITEMS: &[RailItem] = &[
    RailItem {
        id: "threads",
        icon: IconName::MessageSquare,
        label: "Threads",
        label_without_issues: None,
        screen: Some("C1"),
        slot: RailSlot::Top,
    },
    RailItem {
        id: "agents",
        icon: IconName::Bot,
        label: "Agents",
        label_without_issues: None,
        screen: Some("A1"),
        slot: RailSlot::Top,
    },
    RailItem {
        id: "marketplace",
        icon: IconName::Store,
        label: "Marketplace",
        label_without_issues: None,
        screen: Some("U3"),
        slot: RailSlot::Top,
    },
    RailItem {
        id: "pull-requests",
        icon: IconName::GitPullRequestArrow,
        label: "Pull requests and issues",
        label_without_issues: Some("Pull requests"),
        screen: Some("P3"),
        slot: RailSlot::Top,
    },
    RailItem {
        id: "usage",
        icon: IconName::ChartNoAxesColumn,
        label: "Usage",
        label_without_issues: None,
        screen: Some("U1"),
        slot: RailSlot::Top,
    },
    RailItem {
        id: "plugins",
        icon: IconName::Puzzle,
        label: "Plugins",
        label_without_issues: None,
        screen: None,
        slot: RailSlot::Bottom,
    },
    RailItem {
        id: "account",
        icon: IconName::UserRound,
        label: "Account",
        label_without_issues: None,
        screen: None,
        slot: RailSlot::Bottom,
    },
    RailItem {
        id: "settings",
        icon: IconName::Settings,
        label: "Settings",
        label_without_issues: None,
        screen: Some("F8"),
        slot: RailSlot::Bottom,
    },
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RailCapabilities {
    pub pull_requests_supported: bool,
    pub issues_supported: bool,
}

impl Default for RailCapabilities {
    fn default() -> Self {
        Self {
            pull_requests_supported: true,
            issues_supported: true,
        }
    }
}

pub fn visible_items(capabilities: RailCapabilities, slot: RailSlot) -> Vec<&'static RailItem> {
    RAIL_ITEMS
        .iter()
        .filter(|item| item.slot == slot)
        .filter(|item| {
            if item.id == "pull-requests" {
                capabilities.pull_requests_supported
            } else {
                true
            }
        })
        .collect()
}

pub fn label_for(item: &RailItem, capabilities: RailCapabilities) -> &'static str {
    if item.id == "pull-requests" && !capabilities.issues_supported {
        item.label_without_issues.unwrap_or(item.label)
    } else {
        item.label
    }
}

pub fn is_active(item_id: &str, route: &Route) -> bool {
    let pathname = route.pathname();
    match item_id {
        "threads" => route.is_chat_pathname(),
        "agents" => pathname == "/agents",
        "marketplace" => pathname == "/marketplace",
        "pull-requests" => pathname == "/pull-requests" || pathname == "/issues",
        "usage" => pathname == "/usage",
        "settings" => pathname == "/settings" || pathname.starts_with("/settings/"),
        _ => false,
    }
}

pub fn item_for_screen(screen: &str) -> Option<&'static RailItem> {
    RAIL_ITEMS.iter().find(|item| item.screen == Some(screen))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rail_order_and_labels_match_the_web_rail() {
        let top = visible_items(RailCapabilities::default(), RailSlot::Top);
        let labels: Vec<&str> = top.iter().map(|item| item.label).collect();
        assert_eq!(
            labels,
            vec![
                "Threads",
                "Agents",
                "Marketplace",
                "Pull requests and issues",
                "Usage"
            ]
        );
        let bottom = visible_items(RailCapabilities::default(), RailSlot::Bottom);
        let labels: Vec<&str> = bottom.iter().map(|item| item.label).collect();
        assert_eq!(labels, vec!["Plugins", "Account", "Settings"]);
    }

    #[test]
    fn pull_requests_item_hides_or_shortens_from_capabilities() {
        let without_pr = RailCapabilities {
            pull_requests_supported: false,
            issues_supported: true,
        };
        let top = visible_items(without_pr, RailSlot::Top);
        assert!(top.iter().all(|item| item.id != "pull-requests"));

        let without_issues = RailCapabilities {
            pull_requests_supported: true,
            issues_supported: false,
        };
        let item = item_for_screen("P3").unwrap();
        assert_eq!(label_for(item, without_issues), "Pull requests");
        assert_eq!(
            label_for(item, RailCapabilities::default()),
            "Pull requests and issues"
        );
    }

    #[test]
    fn active_rules_follow_the_pathname() {
        assert!(is_active("threads", &Route::parse("/env/thread")));
        assert!(is_active("threads", &Route::parse("/new")));
        assert!(!is_active("threads", &Route::parse("/agents")));
        assert!(is_active("agents", &Route::parse("/agents")));
        assert!(!is_active("agents", &Route::parse("/agents/new")));
        assert!(is_active("marketplace", &Route::parse("/marketplace")));
        assert!(is_active("pull-requests", &Route::parse("/pull-requests")));
        assert!(is_active("pull-requests", &Route::parse("/issues?q=x")));
        assert!(is_active("usage", &Route::parse("/usage")));
        assert!(is_active("settings", &Route::parse("/settings/general")));
        assert!(is_active("settings", &Route::parse("/settings")));
        assert!(!is_active("settings", &Route::parse("/settings-other")));
    }
}

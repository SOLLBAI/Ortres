//! Which parts of the thread details are shown (`threadDetailsItems.ts`).

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::*;
use serde_json::{Map, Value, json};

use super::strings;
use crate::live::{self, Live};

const ITEMS_KEY: &str = "threadDetailsItems";
/// The retired Labs switch, which still says how usage and context start.
const USAGE_KEY: &str = "threadDetailsUsageEnabled";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Item {
    Environment,
    OpenIn,
    Scripts,
    Branch,
    GitActions,
    Changes,
    AgentTasks,
    Servers,
    Automations,
    Lineage,
    SideChats,
    Usage,
    Context,
}

/// Each part with its name in the preferences, which never changes, and its words.
pub const ITEMS: [(Item, &str, &str); 13] = [
    (Item::Environment, "environment", "Environment and worktree"),
    (Item::OpenIn, "openIn", "Open in editor"),
    (Item::Scripts, "scripts", "Project scripts"),
    (Item::Branch, "branch", "Branch and pull request"),
    (Item::GitActions, "gitActions", "Git actions"),
    (Item::Changes, "changes", "Changes"),
    (Item::AgentTasks, "agentTasks", "Agent tasks"),
    (Item::Servers, "servers", "Servers"),
    (Item::Automations, "automations", "Automations"),
    (Item::Lineage, "lineage", "Lineage"),
    (Item::SideChats, "sideChats", "Side chats"),
    (Item::Usage, "usage", "Usage limits"),
    (Item::Context, "context", "Context window"),
];

fn starts_shown(item: Item, preferences: &Value) -> bool {
    match item {
        Item::Usage | Item::Context => preferences[USAGE_KEY] == Value::Bool(true),
        _ => true,
    }
}

pub fn is_shown(item: Item, preferences: &Value) -> bool {
    let id = ITEMS.iter().find(|(held, _, _)| *held == item);
    id.and_then(|(_, id, _)| preferences.get(ITEMS_KEY)?.get(id)?.as_bool())
        .unwrap_or_else(|| starts_shown(item, preferences))
}

/// `isDefaultThreadDetailsVisibility`
pub fn is_default(preferences: &Value) -> bool {
    ITEMS.iter().all(|(item, _, _)| {
        is_shown(*item, preferences) != matches!(item, Item::Usage | Item::Context)
    })
}

/// Holds only what differs from the default, so a later default reaches everyone else.
pub fn with_item(item: Item, id: &str, shown: bool, preferences: &Value) -> Value {
    let mut items = preferences[ITEMS_KEY]
        .as_object()
        .cloned()
        .unwrap_or_default();
    items.shift_remove(id);
    if shown != starts_shown(item, preferences) {
        items.insert(id.to_owned(), Value::Bool(shown));
    }
    Value::Object(items)
}

pub fn preferences(cx: &App) -> Value {
    Live::get(cx).map_or(Value::Null, |live| live.preferences().values().clone())
}

fn save(changes: &[(&str, Value)], window: &mut Window, cx: &mut App) {
    if let Err(error) = live::save_preferences(cx, changes) {
        let note = Notification::error(error.to_string()).title(strings::SAVE_FAILED);
        window.push_notification(note, cx);
    }
}

/// `ThreadDetailsItemsMenuItems`
pub fn menu(menu: PopupMenu, cx: &App) -> PopupMenu {
    let held = preferences(cx);
    let mut menu = menu.label(strings::SHOW_IN_DETAILS);
    for (item, id, label) in ITEMS {
        let shown = is_shown(item, &held);
        menu = menu.item(PopupMenuItem::new(label).checked(shown).on_click(
            move |_, window, cx| {
                let next = with_item(item, id, !shown, &preferences(cx));
                save(&[(ITEMS_KEY, next)], window, cx);
            },
        ));
    }
    menu.separator().item(
        PopupMenuItem::new(strings::RESET)
            .disabled(is_default(&held))
            .on_click(|_, window, cx| {
                let reset = [
                    (ITEMS_KEY, Value::Object(Map::new())),
                    (USAGE_KEY, json!(false)),
                ];
                save(&reset, window, cx);
            }),
    )
}

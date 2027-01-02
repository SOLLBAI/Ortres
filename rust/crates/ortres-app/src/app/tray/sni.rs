//! What the Linux icon says over D-Bus, without D-Bus: its menu, its picture and when it counts
//! as shown. `linux` serves it; it stands here so that it is tested on every system.

use super::TrayCommand;
use crate::app::update_offer::Label;

pub const ROOT: i32 = 0;
const OPEN: i32 = 1;
const UPDATE: i32 = 2;
const SEPARATOR: i32 = 3;
const QUIT: i32 = 4;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub id: i32,
    pub label: String,
    pub enabled: bool,
    pub separator: bool,
}

/// A `_` marks the next letter of a menu label as its key, so a real one is doubled.
fn entry(id: i32, label: &str, enabled: bool) -> Entry {
    Entry {
        id,
        label: label.replace('_', "__"),
        enabled,
        separator: false,
    }
}

/// The entries below the root, as the other systems order them.
pub fn entries(open: &str, quit: &str, update: Option<&Label>) -> Vec<Entry> {
    let mut entries = vec![entry(OPEN, open, true)];
    entries.extend(update.map(|label| entry(UPDATE, &label.text, label.enabled)));
    entries.push(Entry {
        separator: true,
        ..entry(SEPARATOR, "", false)
    });
    entries.push(entry(QUIT, quit, true));
    entries
}

/// What an event of the menu asks for.
pub fn chosen(id: i32, event: &str) -> Option<TrayCommand> {
    match (event, id) {
        ("clicked", OPEN) => Some(TrayCommand::Open),
        ("clicked", UPDATE) => Some(TrayCommand::Update),
        ("clicked", QUIT) => Some(TrayCommand::Quit),
        _ => None,
    }
}

/// `IconPixmap` wants ARGB in network byte order.
pub fn argb_pixels(rgba: &[u8]) -> Vec<u8> {
    let pixels = rgba.as_chunks::<4>().0.iter();
    pixels
        .flat_map(|[red, green, blue, alpha]| [*alpha, *red, *green, *blue])
        .collect()
}

/// The icon can be seen only while a watcher has taken it and has a host that draws it.
pub fn shows(registered: bool, has_host: Option<bool>) -> bool {
    registered && has_host == Some(true)
}

/// Whether an icon that could be seen has gone.
pub fn lost(was_shown: bool, is_shown: bool) -> bool {
    was_shown && !is_shown
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_icon_counts_only_with_a_host_to_draw_it() {
        assert!(shows(true, Some(true)));
        assert!(!shows(true, Some(false)), "GNOME without an extension");
        assert!(!shows(true, None), "no answer");
        assert!(!shows(false, Some(true)));
        assert!(lost(true, false));
        for (was, is) in [(false, false), (false, true), (true, true)] {
            assert!(!lost(was, is));
        }
    }

    #[test]
    fn the_menu_opens_updates_and_quits() {
        let label = Label {
            text: "Update to 2.0_1".to_owned(),
            enabled: false,
        };
        let menu = entries("Open Ortres", "Quit Ortres", Some(&label));
        let said: Vec<&str> = menu.iter().map(|entry| entry.label.as_str()).collect();
        assert_eq!(said, ["Open Ortres", "Update to 2.0__1", "", "Quit Ortres"]);
        assert!(!menu[1].enabled && menu[2].separator);
        assert_eq!(entries("o", "q", None).len(), 3);
        let chosen_by = |id| chosen(id, "clicked");
        assert_eq!(chosen_by(menu[0].id), Some(TrayCommand::Open));
        assert_eq!(chosen_by(menu[1].id), Some(TrayCommand::Update));
        assert_eq!(chosen_by(menu[2].id), None);
        assert_eq!(chosen_by(menu[3].id), Some(TrayCommand::Quit));
        assert_eq!(chosen(menu[3].id, "hovered"), None);
    }

    #[test]
    fn the_picture_turns_to_argb_pixels() {
        assert_eq!(
            argb_pixels(&[1, 2, 3, 4, 5, 6, 7, 8]),
            [4, 1, 2, 3, 8, 5, 6, 7]
        );
    }
}

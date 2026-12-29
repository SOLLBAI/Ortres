//! A server without Node sorts every text by the locale of its machine. In a process of its own,
//! as the locale is chosen once.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use ortres_fs::collation;
use pretty_assertions::assert_eq;

#[test]
fn sorts_every_text_by_the_locale_of_the_machine() {
    collation::sort_alone("sv-SE");
    assert!(collation::set_node_locale("sv-SE"));
    assert!(collation::ported());
    for text in ["a", "中文.md", "\u{20000}", "ơ\u{302}"] {
        assert!(collation::sortable(text), "{text:?}");
        assert!(collation::ascii_sortable(text), "{text:?}");
    }
    let collator = collation::COLLATOR.as_ref().unwrap();
    let mut names = ["ö", "中文", "z", "å", "a"];
    names.sort_by(|left, right| collator.compare(left, right));
    // Swedish sorts these letters after z.
    assert_eq!(names, ["a", "z", "å", "ö", "中文"]);
}

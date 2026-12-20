//! Under a `collationLocale` that is not ported, every guarded sort hands back to Node. A
//! separate test binary, as the collation is chosen once per process.
#![allow(clippy::expect_used)]

use ortres_fs::collation::{self, Unsortable};

#[test]
fn refuses_every_text_under_an_unported_locale() {
    assert!(!collation::set_node_locale("fr-FR"));
    assert!(!collation::ported());
    for text in ["", "abc", "README.md", "2026-09-27T00:17:00.000Z"] {
        assert!(!collation::sortable(text), "{text:?}");
        assert!(!collation::ascii_sortable(text), "{text:?}");
    }
    assert_eq!(collation::check_sortable(["a"]), Err(Unsortable));

    let root = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(root.path().join("alpha")).expect("mkdir");
    let mut partial = root.path().to_str().expect("utf-8").to_string();
    partial.push(std::path::MAIN_SEPARATOR);
    assert_eq!(
        ortres_fs::browse::browse(&partial, None, "/"),
        Some(Err(Unsortable))
    );
}

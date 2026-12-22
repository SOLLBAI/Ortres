use ortres_i18n::message_key;

#[test]
fn open_app() {
    assert_eq!(message_key("Open {app}", None), "8963e62b7e4f94cf");
}

#[test]
fn quit_app() {
    assert_eq!(message_key("Quit {app}", None), "602db2dd51046cc3");
}

#[test]
fn nightly_release_track() {
    assert_eq!(
        message_key("Nightly", Some("release track")),
        "61aa0109862ff7ca"
    );
}

#[test]
fn stable_release_track() {
    assert_eq!(
        message_key("Stable", Some("release track")),
        "f3430cac09a505a0"
    );
}

#[test]
fn you_are_up_to_date() {
    assert_eq!(message_key("You're up to date!", None), "1f12213f4d809e89");
}

#[test]
fn ortres_is_newest() {
    assert_eq!(
        message_key(
            "Ortres {version} is currently the newest version available.",
            None
        ),
        "3f74bada61bacd0e"
    );
}

#[test]
fn unicode_quotes_backslash_tab_and_emoji() {
    assert_eq!(
        message_key("Người dùng \"đã\" gõ \\ tab\t và emoji 😀", None),
        "3fb513244fb932ad"
    );
}

#[test]
fn empty_message() {
    assert_eq!(message_key("", None), "e2b070737b68f01d");
}

#[test]
fn empty_context_is_ignored() {
    assert_eq!(message_key("Open {app}", Some("")), "8963e62b7e4f94cf");
}

/// Keys from the web app's `en.json`: a `<T>` string and a `gt()` string.
#[test]
fn text_written_in_a_t_element_has_its_own_key() {
    assert_eq!(ortres_i18n::jsx_message_key("Panel"), "66213fda21f8d13a");
    assert_eq!(
        ortres_i18n::message_key("Toggle right panel", None),
        "8acd97d5e80bddd3"
    );
    let catalog = ortres_i18n::Catalog::parse(r#"{"66213fda21f8d13a": "Bereich"}"#);
    assert!(matches!(catalog, Ok(catalog)
        if ortres_i18n::translate(&catalog, "Panel", None, &[]) == "Bereich"));
}

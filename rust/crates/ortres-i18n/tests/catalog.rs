use std::path::{Path, PathBuf};

use ortres_i18n::{Catalog, CatalogError, translate};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn desktop_catalog_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../apps/desktop/src/i18n/translations/de.json")
}

#[test]
fn translates_open_with_variable() -> TestResult {
    let de = Catalog::load(&desktop_catalog_path())?;
    assert_eq!(
        translate(&de, "Open {app}", None, &[("app", "Ortres")]),
        "Ortres öffnen"
    );
    Ok(())
}

#[test]
fn translates_quit_with_variable() -> TestResult {
    let de = Catalog::load(&desktop_catalog_path())?;
    assert_eq!(
        translate(&de, "Quit {app}", None, &[("app", "Ortres")]),
        "Ortres beenden"
    );
    Ok(())
}

#[test]
fn finds_a_context_scoped_entry() -> TestResult {
    let path = desktop_catalog_path();
    let de = Catalog::load(&path)?;
    let raw = std::fs::read_to_string(&path)?;
    let json: serde_json::Value = serde_json::from_str(&raw)?;
    let expected = json["61aa0109862ff7ca"]
        .as_str()
        .ok_or_else(|| std::io::Error::other("missing catalog entry"))?;
    assert_eq!(
        translate(&de, "Nightly", Some("release track"), &[]),
        expected
    );
    Ok(())
}

#[test]
fn falls_back_to_the_message_when_missing() {
    let empty = Catalog::empty();
    assert_eq!(
        translate(&empty, "Hello {name}", None, &[("name", "Lan")]),
        "Hello Lan"
    );
}

#[test]
fn leaves_an_unknown_placeholder_as_is() {
    let empty = Catalog::empty();
    assert_eq!(translate(&empty, "Hi {missing}", None, &[]), "Hi {missing}");
}

#[test]
fn fills_placeholders_after_an_unclosed_brace() {
    let empty = Catalog::empty();
    assert_eq!(
        translate(&empty, "a { b {name}", None, &[("name", "x")]),
        "a { b x"
    );
}

#[test]
fn rejects_a_non_object_catalog() -> TestResult {
    let path = std::env::temp_dir().join(format!("ortres-i18n-{}.json", std::process::id()));
    std::fs::write(&path, "[]")?;
    let result = Catalog::load(&path);
    std::fs::remove_file(&path)?;
    assert!(matches!(result, Err(CatalogError::NotAnObject)));
    Ok(())
}

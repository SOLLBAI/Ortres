//! The texts of `formatSetup` in apps/server/src/cli/up.ts. A recording would show the service of
//! the machine that made it.

use pretty_assertions::assert_eq;
use serde_json::json;

use super::*;

fn text(setup: &Setup) -> String {
    setup.text(&Hints {
        up: "t3 up".to_owned(),
        up_no_lan: "t3 up --no-lan".to_owned(),
        connect: "t3 connect".to_owned(),
    })
}

fn installed() -> Setup {
    Setup {
        is_supported: true,
        is_installed: true,
        installed_version: Some("1.2.3".to_owned()),
        ..Setup::default()
    }
}

#[test]
fn shows_a_machine_without_a_service() {
    let setup = Setup {
        is_supported: true,
        ..Setup::default()
    };
    assert_eq!(
        text(&setup),
        "This machine\n  Service        not installed\n  Local network  off\n\nChange access: `t3 up`."
    );
    assert_eq!(
        setup.json(),
        json!({
            "service": {
                "supported": true,
                "installed": false,
                "installedVersion": null,
                "otherBaseDir": null,
            },
            "connect": null,
            "lan": { "enabled": false, "inheritedDefault": false, "hostOverride": null },
        })
    );
    assert!(text(&Setup::default()).contains("  Service        unavailable\n"));
}

#[test]
fn shows_the_access_of_an_installed_service() {
    let kept = Setup {
        connect: Some(false),
        is_connect_revoked: true,
        ..installed()
    };
    assert_eq!(
        text(&kept),
        "This machine\n  Service        installed · t3@1.2.3\n  Ortres Connect off · link revoked. Run `t3 connect`.\n  Local network  on · kept from an older install\n\nAnyone on your LAN or tailnet can reach the port. A pairing code is the only lock.\nOlder installs keep LAN access on. Turn it off: `t3 up --no-lan`.\n\nChange access: `t3 up`."
    );
    assert_eq!(kept.json()["lan"]["inheritedDefault"], true);

    let chosen = Setup {
        connect: Some(true),
        lan: Some(true),
        ..installed()
    };
    let shown = text(&chosen);
    assert!(shown.contains("  Ortres Connect on · your T3 account\n"));
    assert!(shown.contains("  Local network  on · pairing code only\n"));

    let bound = Setup {
        host: Some("10.0.0.7".to_owned()),
        ..installed()
    };
    let shown = text(&bound);
    assert!(shown.contains("  Local network  overridden · ORTRES_HOST=10.0.0.7\n"));
    assert!(!shown.contains("Anyone on your LAN"));
}

#[test]
fn shows_only_the_service_of_another_home() {
    let other = Setup {
        other_base_dir: Some("/other".to_owned()),
        ..installed()
    };
    assert_eq!(
        text(&other),
        "This machine\n  Service        installed for another T3 home · /other\n\nPass `--base-dir '/other'` to manage it."
    );
}

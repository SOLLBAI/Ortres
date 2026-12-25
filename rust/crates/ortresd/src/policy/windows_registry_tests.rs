//! Against throw-away keys under HKCU. Nothing here opens HKLM for writing.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::Arc;

use ortres_shared::managed_policy_file::run::{
    PlatformPolicyDeps, WINDOWS_POLICY_SUBKEY, read_platform_policy,
};
use pretty_assertions::assert_eq;
use serde_json::json;
use winreg::RegValue;
use winreg::enums::HKEY_CURRENT_USER;

use super::*;

const PARENT: &str = "Software\\OrtresTests";

/// A key of this test alone, removed when the test ends.
struct Scratch(String);

impl Scratch {
    fn new(name: &str) -> Self {
        let path = format!("{PARENT}\\managed-policy-{}-{name}", std::process::id());
        RegKey::predef(HKEY_CURRENT_USER)
            .create_subkey(&path)
            .unwrap();
        Self(path)
    }

    fn create(&self, subkey: &str) -> RegKey {
        let path = format!("{}\\{subkey}", self.0);
        let (key, _) = RegKey::predef(HKEY_CURRENT_USER)
            .create_subkey(path)
            .unwrap();
        key
    }

    fn reader(&self) -> ReadMachineKeyFn {
        let path = self.0.clone();
        reader(move || RegKey::predef(HKEY_CURRENT_USER).open_subkey(&path))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let user = RegKey::predef(HKEY_CURRENT_USER);
        let _ = user.delete_subkey_all(&self.0);
        // Goes only once it is empty, so another test's key keeps it.
        let _ = user.delete_subkey(PARENT);
    }
}

fn raw(vtype: RegType, bytes: &[u8]) -> RegValue {
    RegValue {
        bytes: bytes.to_vec(),
        vtype,
    }
}

async fn policy(scratch: &Scratch) -> Result<Option<serde_json::Value>, String> {
    let deps = PlatformPolicyDeps {
        spawn: Arc::new(|_, _| Box::pin(std::future::ready(Err("not on Windows".to_owned())))),
        read_machine_key: scratch.reader(),
        file_exists: Arc::new(|_| Ok(false)),
        read_file: Arc::new(|_| Err("not read".to_owned())),
    };
    read_platform_policy(&deps, "win32", &["codex"])
        .await
        .map(|found| found.map(|found| found.document))
        .map_err(|error| error.to_string())
}

#[tokio::test]
async fn a_key_that_does_not_exist_is_no_policy() {
    let scratch = Scratch::new("missing");
    let read = scratch.reader()(WINDOWS_POLICY_SUBKEY.to_owned()).await;
    assert_eq!(read, Ok(None));
    assert_eq!(policy(&scratch).await, Ok(None));
}

#[tokio::test]
async fn reads_each_value_type_and_the_subkeys() {
    let scratch = Scratch::new("types");
    let key = scratch.create("policy");
    key.set_value("text", &"Acme").unwrap();
    key.set_value("number", &7_u32).unwrap();
    key.set_raw_value("expand", &raw(RegType::REG_EXPAND_SZ, b"a\0\0\0"))
        .unwrap();
    key.set_raw_value("short", &raw(RegType::REG_DWORD, &[1, 0]))
        .unwrap();
    scratch.create("policy\\Clients");

    let read = scratch.reader()("policy".to_owned())
        .await
        .unwrap()
        .unwrap();
    let named = |name: &str| name.to_owned();
    assert_eq!(
        read.values,
        [
            RegistryValue::RegSz {
                name: named("text"),
                data: named("Acme"),
            },
            RegistryValue::RegDword {
                name: named("number"),
                data: 7,
            },
            RegistryValue::Other {
                name: named("expand"),
            },
            RegistryValue::Other {
                name: named("short"),
            },
        ]
    );
    assert_eq!(read.subkeys, ["Clients"]);
}

#[tokio::test]
async fn reads_the_group_policy_values_as_a_document() {
    let scratch = Scratch::new("group-policy");
    let key = scratch.create(WINDOWS_POLICY_SUBKEY);
    key.set_value("Organization", &"Acme").unwrap();
    key.set_value("WebhookTasks", &0_u32).unwrap();
    let document = policy(&scratch).await.unwrap().unwrap();
    assert_eq!(document["organization"], "Acme");
    assert_eq!(document["limits"], json!({ "webhookTasks": false }));
}

#[tokio::test]
async fn refuses_rather_than_reads_no_policy() {
    let scratch = Scratch::new("refused");
    let key = scratch.create(WINDOWS_POLICY_SUBKEY);
    key.set_value("Policy", &"{ not json").unwrap();
    let invalid = policy(&scratch).await.unwrap_err();
    assert!(invalid.contains("it is not valid JSON"), "{invalid}");

    key.set_value("Policy", &1_u32).unwrap();
    let mistyped = policy(&scratch).await.unwrap_err();
    assert!(
        mistyped.contains("its Policy value is not a string (REG_SZ)"),
        "{mistyped}"
    );

    // Longer than `winreg` can read, which must not read as an empty key.
    key.delete_value("Policy").unwrap();
    key.set_value("n".repeat(NAME_BUFFER as usize), &"x")
        .unwrap();
    let unreadable = policy(&scratch).await.unwrap_err();
    assert!(
        unreadable.contains("the registry cannot be read (Windows error 234)"),
        "{unreadable}"
    );
}

#[test]
fn a_failed_read_names_the_windows_error() {
    let denied = io::Error::from_raw_os_error(5);
    assert_eq!(failed(&denied), "Windows error 5");
}

#![allow(dead_code)]
//! Port of `apps/server/src/device/deviceHubNodeArgs.ts`.

/// expo-device-hub detaches emulators without hiding their Windows console. Closing that
/// console terminates the emulator; keep the workaround scoped to the hub process.
pub const WINDOWS_EMULATOR_PRELOAD: &str = r#"
import childProcess from "node:child_process";
import { syncBuiltinESMExports } from "node:module";
import { basename } from "node:path";
const spawn = childProcess.spawn;
childProcess.spawn = function(command, ...args) {
  if (typeof command === "string" && basename(command).toLowerCase() === "emulator.exe") {
    const index = Array.isArray(args[0]) ? 1 : 0;
    args[index] = { ...args[index], detached: false, windowsHide: true };
  }
  return Reflect.apply(spawn, this, [command, ...args]);
};
syncBuiltinESMExports();
"#;

fn is_unreserved(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
        )
}

/// JavaScript's `encodeURIComponent`.
fn encode_uri_component(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if is_unreserved(byte) {
            out.push(char::from(byte));
        } else {
            out.push('%');
            out.push(char::from(HEX[usize::from(byte >> 4)]));
            out.push(char::from(HEX[usize::from(byte & 0x0f)]));
        }
    }
    out
}

pub fn device_hub_node_args(entry_path: &str, platform: &str) -> Vec<String> {
    if platform == "win32" {
        vec![
            "--import".to_string(),
            format!(
                "data:text/javascript,{}",
                encode_uri_component(WINDOWS_EMULATOR_PRELOAD)
            ),
            entry_path.to_string(),
        ]
    } else {
        vec![entry_path.to_string()]
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn windows_uses_the_emulator_preload_and_keeps_the_entry_arg() {
        let args = device_hub_node_args("unused-entry.mjs", "win32");
        assert_eq!(args.len(), 3);
        assert_eq!(args[0], "--import");
        assert_eq!(args[2], "unused-entry.mjs");
        let preload = args[1]
            .strip_prefix("data:text/javascript,")
            .expect("data URL prefix");
        assert!(preload.starts_with(
            "%0Aimport%20childProcess%20from%20%22node%3Achild_process%22%3B%0Aimport%20%7B%20syncBuiltinESMExports%20%7D%20from%20%22node%3Amodule%22%3B%0Aimport%20%7B%20basename%20%7D%20from%20%22node%3Apath%22%3B%0Aconst%20spawn%20%3D%20childProcess.spawn%3B%0A"
        ));
        assert!(preload.ends_with("syncBuiltinESMExports()%3B%0A"));
    }

    #[test]
    fn other_platforms_pass_only_the_entry() {
        assert_eq!(
            device_hub_node_args("unused-entry.mjs", "linux"),
            vec!["unused-entry.mjs".to_string()]
        );
        assert_eq!(
            device_hub_node_args("unused-entry.mjs", "darwin"),
            vec!["unused-entry.mjs".to_string()]
        );
    }

    #[test]
    fn preload_matches_the_device_hub_source() {
        assert!(WINDOWS_EMULATOR_PRELOAD.starts_with(
            "\nimport childProcess from \"node:child_process\";\nimport { syncBuiltinESMExports } from \"node:module\";\n"
        ));
        assert!(WINDOWS_EMULATOR_PRELOAD.contains(
            "if (typeof command === \"string\" && basename(command).toLowerCase() === \"emulator.exe\") {\n    const index = Array.isArray(args[0]) ? 1 : 0;\n    args[index] = { ...args[index], detached: false, windowsHide: true };\n  }\n"
        ));
        assert!(WINDOWS_EMULATOR_PRELOAD.ends_with("syncBuiltinESMExports();\n"));
    }

    #[test]
    fn encode_uri_component_keeps_unreserved_and_percent_encodes_the_rest() {
        assert_eq!(
            encode_uri_component("abcXYZ019-_.!~*'()"),
            "abcXYZ019-_.!~*'()"
        );
        assert_eq!(encode_uri_component("a b/c\nd"), "a%20b%2Fc%0Ad");
        assert_eq!(encode_uri_component("{\"x\":1}"), "%7B%22x%22%3A1%7D");
        assert_eq!(encode_uri_component("ä"), "%C3%A4");
    }
}

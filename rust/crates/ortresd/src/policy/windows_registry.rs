//! `layerWindowsRegistry` of `packages/shared/src/managedPolicyFile.ts`: the registry read through
//! the Win32 API, so a missing key and a failed read come back apart and a blocked reg.exe does
//! not matter. It only reads.

use std::io;
use std::sync::Arc;

use ortres_shared::managed_policy_file::run::{ReadMachineKeyFn, RegistryKey, RegistryValue};
use winreg::RegKey;
use winreg::enums::{HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY, RegType};

const ERROR_FILE_NOT_FOUND: i32 = 2;
const ERROR_MORE_DATA: i32 = 234;
/// `winreg` reads each value name into a buffer of this many UTF-16 units.
const NAME_BUFFER: u32 = 2048;

/// `WindowsRegistry.readMachineKey`: HKLM in the 64-bit view.
pub fn read_machine_key() -> ReadMachineKeyFn {
    reader(|| Ok(RegKey::predef(HKEY_LOCAL_MACHINE)))
}

/// Reads subkeys of `root`, which a test points at a key of its own.
fn reader(root: impl Fn() -> io::Result<RegKey> + Send + Sync + 'static) -> ReadMachineKeyFn {
    Arc::new(move |subkey| {
        let read = root().and_then(|root| read_key(&root, &subkey));
        Box::pin(std::future::ready(read.map_err(|error| failed(&error))))
    })
}

/// `WindowsRegistryError.message`.
fn failed(error: &io::Error) -> String {
    match error.raw_os_error() {
        Some(code) => format!("Windows error {code}"),
        None => error.to_string(),
    }
}

/// `readKey`: `None` only for a key that does not exist.
fn read_key(root: &RegKey, subkey: &str) -> io::Result<Option<RegistryKey>> {
    let key = match root.open_subkey_with_flags(subkey, KEY_READ | KEY_WOW64_64KEY) {
        Ok(key) => key,
        Err(error) if error.raw_os_error() == Some(ERROR_FILE_NOT_FOUND) => return Ok(None),
        Err(error) => return Err(error),
    };
    // Past its buffer `winreg` would tell the registry it has more room than it does.
    if key.query_info()?.max_value_name_len >= NAME_BUFFER {
        return Err(io::Error::from_raw_os_error(ERROR_MORE_DATA));
    }
    let mut values = Vec::new();
    for value in key.enum_values() {
        let (name, value) = value?;
        values.push(match value.vtype {
            RegType::REG_SZ => RegistryValue::RegSz {
                name,
                data: text(&value.bytes),
            },
            RegType::REG_DWORD => match <[u8; 4]>::try_from(value.bytes.as_slice()) {
                Ok(bytes) => RegistryValue::RegDword {
                    name,
                    data: i64::from(u32::from_le_bytes(bytes)),
                },
                Err(_) => RegistryValue::Other { name },
            },
            _ => RegistryValue::Other { name },
        });
    }
    let subkeys = key.enum_keys().collect::<io::Result<Vec<_>>>()?;
    Ok(Some(RegistryKey { values, subkeys }))
}

/// `stored.toString("utf16le").replace(/\0+$/, "")`.
fn text(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .collect();
    String::from_utf16_lossy(&units)
        .trim_end_matches('\0')
        .to_owned()
}

#[cfg(test)]
#[path = "windows_registry_tests.rs"]
mod tests;

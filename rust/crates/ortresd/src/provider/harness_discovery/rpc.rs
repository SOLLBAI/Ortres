//! `server.discoverHarnesses`. The scan reads only this machine's files and `PATH`; the `PATH`
//! is the one Node repaired.

use std::sync::{Arc, LazyLock};

use futures::FutureExt as _;
use ortres_protocol::Failure;
use serde_json::Value;

use super::scan::{ScanHost, scan_harnesses};
use super::scan_desktop_apps::{HarnessDiscoveryInput, HarnessDiscoveryService};
use crate::methods::{Deferred, hand_back_because};
use crate::owned_tables::{now_iso, now_millis};

pub const DISCOVER_HARNESSES: &str = "server.discoverHarnesses";

/// `HarnessDiscoveryInput`, for the payloads its decode keeps as they are.
fn read_input(payload: &Value) -> Option<HarnessDiscoveryInput> {
    let mut input = HarnessDiscoveryInput::default();
    for (key, value) in payload.as_object()? {
        match key.as_str() {
            "fresh" => input.fresh = value.as_bool()?,
            _ => return None,
        }
    }
    Some(input)
}

pub fn is_valid_input(payload: &Value) -> bool {
    read_input(payload).is_some()
}

fn scan_host() -> Option<ScanHost> {
    let environment: std::collections::HashMap<_, _> = crate::usage_instances::node_environment()?
        .into_iter()
        .collect();
    // `os.homedir()` reads `HOME` (`USERPROFILE` on Windows) of the repaired environment.
    let variable = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    let home = environment
        .get(variable)
        .cloned()
        .unwrap_or_else(ortres_shared::host_process::home_directory);
    Some(ScanHost {
        home,
        platform: ortres_shared::host_process::platform().to_owned(),
        environment,
    })
}

/// The one service of this server, whose cache every connection shares.
pub static DISCOVERY: LazyLock<Arc<HarnessDiscoveryService>> = LazyLock::new(|| {
    Arc::new(HarnessDiscoveryService::make(
        Arc::new(|| {
            tokio::task::spawn_blocking(|| {
                let host = scan_host().ok_or_else(|| "no environment".to_owned())?;
                Ok(scan_harnesses(&host, now_iso()))
            })
            .map(|scanned| scanned.unwrap_or_else(|error| Err(error.to_string())))
            .boxed()
        }),
        Arc::new(now_millis),
        Arc::new(now_iso),
    ))
});

pub async fn discover(payload: &Value) -> Result<Value, Failure> {
    let input = read_input(payload).ok_or_else(|| hand_back_because(Deferred::Gate))?;
    if crate::usage_instances::node_environment().is_none() {
        return Err(hand_back_because(Deferred::Unsupported));
    }
    serde_json::to_value(DISCOVERY.discover(input).await)
        .map_err(|_| hand_back_because(Deferred::Unsupported))
}

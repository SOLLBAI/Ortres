#![allow(dead_code)]

//! Port of `apps/server/src/sourceControl/builtInDrivers.ts`.
//!
//! The built-in driver list is an input until every host has a Rust driver.

use std::sync::Arc;

use crate::forge::source_control_core::server_driver::{
    SourceControlDriver, SourceControlDriverInstance, SourceControlDriverServices,
};

/// `SourceControlDriverEntry`.
#[derive(Clone)]
pub struct SourceControlDriverEntry {
    pub driver: SourceControlDriver,
    pub instance: SourceControlDriverInstance,
}

/// `SourceControlDrivers`: every driver's instance, in registry order.
pub type SourceControlDrivers = Arc<[SourceControlDriverEntry]>;

/// `FLAGGED_DRIVERS` with the flag's value: drivers offered only while their flag is on.
fn offered(kind: &str, tanstack_source: bool) -> bool {
    kind != "tanstack-source" || tanstack_source
}

/// `make`: builds each offered driver once, one after the other.
pub async fn make(
    drivers: Vec<SourceControlDriver>,
    tanstack_source: bool,
    services: SourceControlDriverServices,
) -> SourceControlDrivers {
    let mut entries = Vec::new();
    for driver in drivers {
        if offered(&driver.kind, tanstack_source) {
            let instance = (driver.make)(services.clone()).await;
            entries.push(SourceControlDriverEntry { driver, instance });
        }
    }
    entries.into()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn offers_the_flagged_driver_only_while_its_flag_is_on() {
        assert!(offered("github", false));
        assert!(!offered("tanstack-source", false));
        assert!(offered("tanstack-source", true));
    }
}

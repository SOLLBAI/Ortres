#![allow(dead_code)]

//! Port of `packages/provider-pi/src/server/flavor.ts`: the Pi provider flavor descriptor.

use crate::usage_record::UsageProviderKind;

/// `PiFlavor`. `driverKind` is a `ProviderDriverKind` string: the contract type is not
/// generated in `ortres-types` yet, so the validated wire string is kept as a static str.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PiFlavor {
    pub driver_kind: &'static str,
    pub display_name: &'static str,
    pub binary_name: &'static str,
    pub npm_package_name: &'static str,
    pub mise_tool: Option<&'static str>,
    pub probe_dir_name: &'static str,
    pub default_agent_dir_segments: &'static [&'static str],
    pub usage_provider: UsageProviderKind,
}

pub const PI_FLAVOR: PiFlavor = PiFlavor {
    driver_kind: "pi",
    display_name: "Pi",
    binary_name: "pi",
    npm_package_name: "@earendil-works/pi-coding-agent",
    mise_tool: Some("pi"),
    probe_dir_name: "pi-status-probe",
    default_agent_dir_segments: &[".pi", "agent"],
    usage_provider: UsageProviderKind::Pi,
};

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn describes_the_pi_flavor() {
        assert_eq!(PI_FLAVOR.driver_kind, "pi");
        assert_eq!(PI_FLAVOR.display_name, "Pi");
        assert_eq!(PI_FLAVOR.binary_name, "pi");
        assert_eq!(
            PI_FLAVOR.npm_package_name,
            "@earendil-works/pi-coding-agent"
        );
        assert_eq!(PI_FLAVOR.mise_tool, Some("pi"));
        assert_eq!(PI_FLAVOR.probe_dir_name, "pi-status-probe");
        assert_eq!(PI_FLAVOR.default_agent_dir_segments, &[".pi", "agent"]);
        assert_eq!(PI_FLAVOR.usage_provider, UsageProviderKind::Pi);
    }

    #[test]
    fn keeps_the_driver_and_usage_provider_wire_values_in_sync() {
        assert_eq!(PI_FLAVOR.driver_kind, PI_FLAVOR.usage_provider.as_str());
        assert!(PI_FLAVOR.mise_tool.is_some());
        assert!(
            PI_FLAVOR
                .default_agent_dir_segments
                .first()
                .is_some_and(|segment| !segment.is_empty())
        );
    }
}

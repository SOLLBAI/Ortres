//! `connection/diagnosis.ts` for a direct route: what failed on the way to an environment, and
//! what to try.

use ortres_client::supervisor::reducer::{
    ConnectionAttemptError, ConnectionBlockedReason, ConnectionTransientReason, NetworkStatus,
    SupervisorConnectionPhase, SupervisorConnectionState,
};
use ortres_shared::host_classification::{
    is_local_loopback_host, is_private_network_host, is_shared_address_space_host, is_tailnet_host,
};
use ortres_shared::url::parse_url;

use super::strings as copy;
use crate::screens::snooze::iso_from_ms;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hop {
    Failed,
    Unchecked,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnosis {
    pub headline: String,
    pub hops: [(String, Hop); 2],
    pub steps: Vec<String>,
    pub facts: Vec<(&'static str, String)>,
}

/// The server speaks another protocol than this app, which no retry changes.
pub fn is_unsupported(state: &SupervisorConnectionState) -> bool {
    state.phase == SupervisorConnectionPhase::Blocked
        && matches!(
            state.last_failure,
            Some(ConnectionAttemptError::Blocked {
                reason: ConnectionBlockedReason::Unsupported,
                ..
            })
        )
}

/// Someone there has to let this device in; it is not a fault.
pub fn waits_for_approval(state: &SupervisorConnectionState) -> bool {
    matches!(
        state.last_failure,
        Some(ConnectionAttemptError::Transient {
            reason: ConnectionTransientReason::ApprovalPending,
            ..
        })
    ) && matches!(
        state.phase,
        SupervisorConnectionPhase::Connecting | SupervisorConnectionPhase::Backoff
    )
}

fn reason(failure: &ConnectionAttemptError) -> &'static str {
    use ConnectionBlockedReason as Blocked;
    use ConnectionTransientReason as Transient;
    match failure {
        ConnectionAttemptError::Transient { reason, .. } => match reason {
            Transient::Network => "network",
            Transient::Timeout => "timeout",
            Transient::Transport => "transport",
            Transient::EndpointUnavailable => "endpoint-unavailable",
            Transient::RelayUnavailable => "relay-unavailable",
            Transient::RemoteUnavailable => "remote-unavailable",
            Transient::SessionPending => "session-pending",
            Transient::ApprovalPending => "approval-pending",
        },
        ConnectionAttemptError::Blocked { reason, .. } => match reason {
            Blocked::Authentication => "authentication",
            Blocked::Configuration => "configuration",
            Blocked::Permission => "permission",
            Blocked::Unsupported => "unsupported",
        },
    }
}

/// `None` while nothing has failed, or when there is nothing to retry.
pub fn diagnose(
    host: &str,
    state: &SupervisorConnectionState,
    server_version: Option<&str>,
) -> Option<Diagnosis> {
    if state.phase == SupervisorConnectionPhase::Connected || is_unsupported(state) {
        return None;
    }
    let is_offline = state.network == NetworkStatus::Offline
        || state.phase == SupervisorConnectionPhase::Offline;
    let failure = state.last_failure.as_ref();
    if !is_offline && failure.is_none() {
        return None;
    }
    let cause = failure.map(reason);
    let (headline, steps) = if is_offline {
        (
            copy::DEVICE_OFFLINE.to_owned(),
            vec![copy::GO_ONLINE.to_owned()],
        )
    } else {
        match cause {
            Some("authentication") => (copy::not_accepted(host), vec![copy::pair_again(host)]),
            Some("permission") => (copy::not_accepted(host), copy::make_sure_it_runs(host)),
            Some("approval-pending") => (copy::waits_for_approval(host), copy::approve_there(host)),
            _ => (copy::did_not_respond(host), copy::make_sure_it_runs(host)),
        }
    };
    let (device, server) = if is_offline {
        (Hop::Failed, Hop::Unchecked)
    } else {
        (Hop::Unchecked, Hop::Failed)
    };
    let error = failure.map(|failure| match failure {
        ConnectionAttemptError::Transient { detail, .. }
        | ConnectionAttemptError::Blocked { detail, .. } => detail.clone(),
    });
    let retry_at = state.retry_at.and_then(|at| i64::try_from(at).ok());
    let facts = [
        (
            "Cause",
            if is_offline { Some("offline") } else { cause }.map(str::to_owned),
        ),
        (
            "Attempts",
            (state.attempt > 0).then(|| state.attempt.to_string()),
        ),
        ("Next retry", retry_at.map(iso_from_ms)),
        ("Route", Some("Direct".to_owned())),
        ("App version", Some(env!("CARGO_PKG_VERSION").to_owned())),
        ("Host version", server_version.map(str::to_owned)),
        ("Error", error),
    ];
    Some(Diagnosis {
        headline,
        hops: [
            (copy::THIS_DEVICE.to_owned(), device),
            (copy::ortres_on(host), server),
        ],
        steps,
        facts: facts
            .into_iter()
            .filter_map(|(label, value)| Some((label, value.filter(|it| !it.is_empty())?)))
            .collect(),
    })
}

impl Diagnosis {
    /// One plain-text block for bug reports.
    pub fn text(&self, host: &str) -> String {
        let mut lines = vec![
            format!("Ortres connection to {host}: {}", self.headline),
            String::new(),
        ];
        lines.extend(self.hops.iter().map(|(label, hop)| {
            let mark = match hop {
                Hop::Failed => "FAILED",
                Hop::Unchecked => "not checked",
            };
            format!("{label}: {mark}")
        }));
        lines.push(String::new());
        lines.extend(
            self.facts
                .iter()
                .map(|(label, value)| format!("{label}: {value}")),
        );
        lines.join("\n")
    }
}

/// How long until the next attempt, in the words of the row.
pub fn retrying(retry_at: u64, now: i64) -> String {
    let left = i64::try_from(retry_at).unwrap_or(i64::MAX) - now;
    if left > 0 {
        format!("retrying in {}s", (left - 1) / 1000 + 1)
    } else {
        "retrying".to_owned()
    }
}

/// The kind of a direct route, in words.
pub fn route_label(address: &str) -> &'static str {
    let url = parse_url(address, None);
    let Some((url, host)) = url
        .as_ref()
        .and_then(|url| url.host_str().map(|host| (url, host)))
    else {
        return "Public";
    };
    if url.scheme() == "ssh" {
        "SSH"
    } else if is_local_loopback_host(host) {
        copy::THIS_DEVICE
    } else if is_tailnet_host(host) {
        if url.scheme() == "https" {
            "Tailscale HTTPS"
        } else {
            "Tailscale"
        }
    } else if is_shared_address_space_host(host) {
        "VPN"
    } else if is_private_network_host(host) {
        "LAN"
    } else {
        "Public"
    }
}

/// `connectionSecurityBadge` for a direct route.
pub fn security(address: &str) -> Option<&'static str> {
    let url = parse_url(address, None)?;
    let host = url.host_str()?;
    Some(if url.scheme() == "ssh" {
        "E2EE (Tailscale / SSH)"
    } else if is_local_loopback_host(host) {
        "Local"
    } else if is_tailnet_host(host) || is_shared_address_space_host(host) {
        "E2EE (Tailscale / SSH)"
    } else if url.scheme() == "https" {
        "TLS only"
    } else {
        "Unencrypted"
    })
}

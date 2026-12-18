//! Memory-aware admission for harness processes, ported from
//! `apps/server/src/orchestration-v2/SessionAdmission.ts`.

pub const MIB: i64 = 1024 * 1024;
pub const MEASURED_PROCESS_BYTES: [(&str, i64); 6] = [
    ("opencode", 1100 * MIB),
    ("acpRegistry", 320 * MIB),
    ("kiro", 320 * MIB),
    ("grok", 320 * MIB),
    ("fx", 320 * MIB),
    ("cursor", 320 * MIB),
];
pub const DEFAULT_PROCESS_BYTES: i64 = 512 * MIB;
/// The desktop's `critical` memory level: admission keeps at least this share free.
pub const FREE_MEMORY_FLOOR_RATIO: f64 = 0.07;
/// The desktop's `elevated` memory level: idle sessions are released right away below it.
pub const MEMORY_PRESSURE_RATIO: f64 = 0.15;

/// `estimatedProcessBytes`.
pub fn estimated_process_bytes(driver: &str) -> i64 {
    MEASURED_PROCESS_BYTES
        .iter()
        .find(|(name, _)| *name == driver)
        .map(|(_, bytes)| *bytes)
        .unwrap_or(DEFAULT_PROCESS_BYTES)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostMemory {
    pub available_memory_bytes: i64,
    pub total_memory_bytes: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AdmissionInput {
    /// `None` when host memory cannot be read: only the process cap applies.
    pub host: Option<HostMemory>,
    /// Live harness processes, counting a shared process once.
    pub live_processes: i64,
    /// Opens admitted but not yet resident, so their memory is not in the host reading yet.
    pub reserved_bytes: i64,
    /// Zero when the session joins a live shared process.
    pub candidate_bytes: i64,
    /// Memory a release already made room for that the current reading may still count as used.
    pub freed_bytes: Option<i64>,
    /// Operator cap on live processes; 0 is no cap.
    pub max_live_processes: i64,
    pub floor_bytes: Option<i64>,
}

/// `admits`.
pub fn admits(input: &AdmissionInput) -> bool {
    if input.candidate_bytes > 0
        && input.max_live_processes > 0
        && input.live_processes >= input.max_live_processes
    {
        return false;
    }
    if input.candidate_bytes == 0 {
        return true;
    }
    let Some(host) = input.host else {
        return true;
    };
    if input.live_processes == 0 && input.reserved_bytes == 0 {
        return true;
    }
    let floor = match input.floor_bytes {
        Some(floor_bytes) => floor_bytes as f64,
        None => host.total_memory_bytes as f64 * FREE_MEMORY_FLOOR_RATIO,
    };
    let freed_bytes = input.freed_bytes.unwrap_or(0);
    (host.available_memory_bytes as f64 + freed_bytes as f64
        - input.reserved_bytes as f64
        - input.candidate_bytes as f64)
        >= floor
}

/// `underMemoryPressure`.
pub fn under_memory_pressure(host: Option<&HostMemory>) -> bool {
    match host {
        Some(host) => {
            host.total_memory_bytes > 0
                && (host.available_memory_bytes as f64)
                    < host.total_memory_bytes as f64 * MEMORY_PRESSURE_RATIO
        }
        None => false,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn host(available_memory_bytes: i64, total_memory_bytes: i64) -> HostMemory {
        HostMemory {
            available_memory_bytes,
            total_memory_bytes,
        }
    }

    #[test]
    fn estimates_measured_and_default_process_bytes() {
        assert_eq!(estimated_process_bytes("opencode"), 1100 * MIB);
        assert_eq!(estimated_process_bytes("acpRegistry"), 320 * MIB);
        assert_eq!(estimated_process_bytes("kiro"), 320 * MIB);
        assert_eq!(estimated_process_bytes("grok"), 320 * MIB);
        assert_eq!(estimated_process_bytes("fx"), 320 * MIB);
        assert_eq!(estimated_process_bytes("cursor"), 320 * MIB);
        assert_eq!(
            estimated_process_bytes("unknown-driver"),
            DEFAULT_PROCESS_BYTES
        );
    }

    #[test]
    fn process_cap_applies_before_the_zero_byte_shortcut() {
        let capped = AdmissionInput {
            host: Some(host(1000 * MIB, 1000 * MIB)),
            live_processes: 2,
            reserved_bytes: 0,
            candidate_bytes: MIB,
            freed_bytes: None,
            max_live_processes: 2,
            floor_bytes: None,
        };
        assert!(!admits(&capped));
        let joining = AdmissionInput {
            candidate_bytes: 0,
            ..capped
        };
        assert!(admits(&joining));
    }

    #[test]
    fn a_candidate_joining_a_live_process_adds_no_process() {
        let joining = AdmissionInput {
            host: Some(host(0, 1000 * MIB)),
            live_processes: 5,
            reserved_bytes: 900 * MIB,
            candidate_bytes: 0,
            freed_bytes: None,
            max_live_processes: 2,
            floor_bytes: None,
        };
        assert!(admits(&joining));
    }

    #[test]
    fn unknown_host_memory_leaves_only_the_process_cap() {
        let unknown = AdmissionInput {
            host: None,
            live_processes: 3,
            reserved_bytes: 900 * MIB,
            candidate_bytes: 100 * MIB,
            freed_bytes: None,
            max_live_processes: 0,
            floor_bytes: None,
        };
        assert!(admits(&unknown));
    }

    #[test]
    fn the_first_process_is_admitted_even_on_a_busy_machine() {
        let first = AdmissionInput {
            host: Some(host(1, 1000 * MIB)),
            live_processes: 0,
            reserved_bytes: 0,
            candidate_bytes: 100 * MIB,
            freed_bytes: None,
            max_live_processes: 0,
            floor_bytes: None,
        };
        assert!(admits(&first));
    }

    #[test]
    fn keeps_the_free_memory_floor_after_paying_the_candidate() {
        let at_floor = AdmissionInput {
            host: Some(host(140 * MIB, 1000 * MIB)),
            live_processes: 1,
            reserved_bytes: 20 * MIB,
            candidate_bytes: 50 * MIB,
            freed_bytes: None,
            max_live_processes: 0,
            floor_bytes: None,
        };
        assert!(admits(&at_floor));
        let below_floor = AdmissionInput {
            candidate_bytes: 51 * MIB,
            ..at_floor
        };
        assert!(!admits(&below_floor));
    }

    #[test]
    fn freed_memory_and_floor_override_adjust_admission() {
        let without_freed = AdmissionInput {
            host: Some(host(100 * MIB, 1000 * MIB)),
            live_processes: 1,
            reserved_bytes: 20 * MIB,
            candidate_bytes: 30 * MIB,
            freed_bytes: None,
            max_live_processes: 0,
            floor_bytes: None,
        };
        assert!(!admits(&without_freed));
        let with_freed = AdmissionInput {
            freed_bytes: Some(20 * MIB),
            ..without_freed
        };
        assert!(admits(&with_freed));
        let custom_floor_ok = AdmissionInput {
            host: Some(host(150 * MIB, 1000 * MIB)),
            live_processes: 1,
            reserved_bytes: 20 * MIB,
            candidate_bytes: 20 * MIB,
            freed_bytes: None,
            max_live_processes: 0,
            floor_bytes: Some(100 * MIB),
        };
        assert!(admits(&custom_floor_ok));
        let custom_floor_fail = AdmissionInput {
            floor_bytes: Some(111 * MIB),
            ..custom_floor_ok
        };
        assert!(!admits(&custom_floor_fail));
    }

    #[test]
    fn reports_memory_pressure_below_the_elevated_ratio() {
        assert!(!under_memory_pressure(None));
        assert!(!under_memory_pressure(Some(&host(0, 0))));
        assert!(under_memory_pressure(Some(&host(149 * MIB, 1000 * MIB))));
        assert!(!under_memory_pressure(Some(&host(150 * MIB, 1000 * MIB))));
    }

    #[test]
    fn exposes_the_ratio_constants() {
        assert_eq!(MIB, 1_048_576);
        assert_eq!(DEFAULT_PROCESS_BYTES, 512 * MIB);
        assert_eq!(FREE_MEMORY_FLOOR_RATIO, 0.07);
        assert_eq!(MEMORY_PRESSURE_RATIO, 0.15);
    }
}

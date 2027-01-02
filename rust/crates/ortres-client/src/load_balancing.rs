/// The fields of `HostResourcesSnapshot` this module reads.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HostResourcesSnapshot {
    /// `sampledAt`, epoch ms
    pub sampled_at: i64,
    /// `cpuUtilization`, 0..=1, `None` = null
    pub cpu_utilization: Option<f64>,
    /// `cpuCount`
    pub cpu_count: u64,
    /// `availableMemoryBytes`
    pub available_memory_bytes: u64,
    /// `totalMemoryBytes`
    pub total_memory_bytes: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LoadBalancingCandidate {
    /// `environmentId`
    pub environment_id: String,
    pub resources: Option<HostResourcesSnapshot>,
    /// `receivedAt`, client receipt time in epoch ms (optional in TS)
    pub received_at: Option<i64>,
    pub weight: f64,
}

/// `chooseLoadBalancedEnvironment`.
pub fn choose_load_balanced_environment(
    candidates: &[LoadBalancingCandidate],
    now: i64,
) -> Option<String> {
    let mut selected: Option<String> = None;
    let mut best_score = 0.0_f64;
    for candidate in candidates {
        let sampled_at = candidate
            .received_at
            .or_else(|| candidate.resources.map(|resources| resources.sampled_at))
            .unwrap_or(0);
        let Some(resources) = candidate.resources else {
            continue;
        };
        let weight = candidate.weight;
        if !weight.is_finite()
            || weight <= 0.0
            || (now as i128 - sampled_at as i128) > 15_000
            || (sampled_at as i128) > (now as i128) + 5_000
        {
            continue;
        }
        let Some(cpu_utilization) = resources.cpu_utilization else {
            continue;
        };
        if cpu_utilization >= 0.95 || resources.total_memory_bytes == 0 || resources.cpu_count == 0
        {
            continue;
        }
        let memory_available =
            resources.available_memory_bytes as f64 / resources.total_memory_bytes as f64;
        if memory_available <= 0.05 {
            continue;
        }
        let score = weight
            * resources.cpu_count as f64
            * (1.0 - cpu_utilization)
            * resources.available_memory_bytes as f64;
        if score > best_score {
            selected = Some(candidate.environment_id.clone());
            best_score = score;
        }
    }
    selected
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn res() -> HostResourcesSnapshot {
        HostResourcesSnapshot {
            sampled_at: 1000,
            cpu_utilization: Some(0.5),
            cpu_count: 8,
            available_memory_bytes: 8,
            total_memory_bytes: 16,
        }
    }

    fn candidate(
        environment_id: &str,
        resources: Option<HostResourcesSnapshot>,
        weight: f64,
        received_at: Option<i64>,
    ) -> LoadBalancingCandidate {
        LoadBalancingCandidate {
            environment_id: environment_id.to_owned(),
            resources,
            received_at,
            weight,
        }
    }

    fn normal(environment_id: &str, resources: HostResourcesSnapshot) -> LoadBalancingCandidate {
        candidate(environment_id, Some(resources), 1.0, Some(9000))
    }

    #[test]
    fn picks_the_higher_score_and_keeps_the_first_on_ties() {
        let a = normal("a", res());
        let b = normal(
            "b",
            HostResourcesSnapshot {
                cpu_utilization: Some(0.25),
                ..res()
            },
        );
        assert_eq!(
            choose_load_balanced_environment(&[a.clone(), b.clone()], 10_000),
            Some("b".to_owned())
        );
        let lighter = candidate("b", Some(b.resources.unwrap()), 0.5, Some(9000));
        assert_eq!(
            choose_load_balanced_environment(&[a.clone(), lighter], 10_000),
            Some("a".to_owned())
        );
        let same = normal("b", res());
        assert_eq!(
            choose_load_balanced_environment(&[a, same], 10_000),
            Some("a".to_owned())
        );
    }

    #[test]
    fn applies_the_sample_age_window() {
        let a = candidate("a", Some(res()), 1.0, None);
        assert_eq!(
            choose_load_balanced_environment(&[a], 10_000),
            Some("a".to_owned())
        );
        assert_eq!(
            choose_load_balanced_environment(
                &[candidate("a", Some(res()), 1.0, Some(-5000))],
                10_000
            ),
            Some("a".to_owned())
        );
        assert_eq!(
            choose_load_balanced_environment(
                &[candidate("a", Some(res()), 1.0, Some(-5001))],
                10_000
            ),
            None
        );
        assert_eq!(
            choose_load_balanced_environment(
                &[candidate("a", Some(res()), 1.0, Some(15000))],
                10_000
            ),
            Some("a".to_owned())
        );
        assert_eq!(
            choose_load_balanced_environment(
                &[candidate("a", Some(res()), 1.0, Some(15001))],
                10_000
            ),
            None
        );
        let old_a = candidate(
            "a",
            Some(HostResourcesSnapshot {
                sampled_at: 5000,
                ..res()
            }),
            1.0,
            None,
        );
        let old_b = candidate(
            "b",
            Some(HostResourcesSnapshot {
                sampled_at: 4999,
                ..res()
            }),
            1.0,
            None,
        );
        assert_eq!(
            choose_load_balanced_environment(&[old_a.clone(), old_b.clone()], 20_000),
            Some("a".to_owned())
        );
        assert_eq!(
            choose_load_balanced_environment(&[old_a, old_b], 19_999),
            Some("a".to_owned())
        );
    }

    #[test]
    fn skips_overloaded_and_low_memory_hosts() {
        let a = normal(
            "a",
            HostResourcesSnapshot {
                cpu_utilization: None,
                ..res()
            },
        );
        let b = normal(
            "b",
            HostResourcesSnapshot {
                cpu_utilization: Some(0.95),
                ..res()
            },
        );
        let c = normal(
            "c",
            HostResourcesSnapshot {
                cpu_utilization: Some(0.94),
                ..res()
            },
        );
        assert_eq!(
            choose_load_balanced_environment(&[a, b, c], 10_000),
            Some("c".to_owned())
        );
        let low = normal(
            "a",
            HostResourcesSnapshot {
                available_memory_bytes: 1,
                total_memory_bytes: 20,
                ..res()
            },
        );
        let enough = normal(
            "b",
            HostResourcesSnapshot {
                available_memory_bytes: 2,
                total_memory_bytes: 20,
                ..res()
            },
        );
        assert_eq!(
            choose_load_balanced_environment(&[low, enough], 10_000),
            Some("b".to_owned())
        );
    }

    #[test]
    fn skips_ineligible_candidates_and_empty_lists() {
        let skipped = [
            candidate("a", None, 1.0, None),
            candidate("b", Some(res()), f64::INFINITY, Some(9000)),
            candidate("c", Some(res()), f64::NAN, Some(9000)),
            candidate("d", Some(res()), -1.0, Some(9000)),
            normal(
                "e",
                HostResourcesSnapshot {
                    cpu_count: 0,
                    ..res()
                },
            ),
            normal(
                "f",
                HostResourcesSnapshot {
                    total_memory_bytes: 0,
                    ..res()
                },
            ),
        ];
        assert_eq!(choose_load_balanced_environment(&skipped, 10_000), None);
        assert_eq!(choose_load_balanced_environment(&[], 10_000), None);
    }

    #[test]
    fn weighs_free_memory_by_amount_rather_than_share() {
        let large = normal(
            "large",
            HostResourcesSnapshot {
                available_memory_bytes: 60_000_000_000,
                total_memory_bytes: 256_000_000_000,
                ..res()
            },
        );
        let small = normal(
            "small",
            HostResourcesSnapshot {
                available_memory_bytes: 12_000_000_000,
                total_memory_bytes: 16_000_000_000,
                ..res()
            },
        );
        assert_eq!(
            choose_load_balanced_environment(&[small.clone(), large.clone()], 10_000),
            Some("large".to_owned())
        );
        assert_eq!(
            choose_load_balanced_environment(&[large, small], 10_000),
            Some("large".to_owned())
        );
    }

    #[test]
    fn weighs_cpu_count_when_utilization_is_zero() {
        let a = normal(
            "a",
            HostResourcesSnapshot {
                cpu_utilization: Some(0.0),
                ..res()
            },
        );
        let b = normal(
            "b",
            HostResourcesSnapshot {
                cpu_utilization: Some(0.0),
                cpu_count: 16,
                ..res()
            },
        );
        assert_eq!(
            choose_load_balanced_environment(&[a, b], 10_000),
            Some("b".to_owned())
        );
    }
}

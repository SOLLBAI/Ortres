/// One entry of `gatewayQueue.waiting`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InferenceGatewayWaitingEntry {
    pub thread_id: Option<String>,
    pub position: i64,
}

/// The fields of `InferenceServerSnapshot` read here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InferenceServerQueueSnapshot {
    pub id: String,
    pub display_name: String,
    /// `gatewayQueue?.waiting`; `None` when the server has no gateway queue.
    pub waiting: Option<Vec<InferenceGatewayWaitingEntry>>,
}

/// TS `ThreadInferenceWait`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreadInferenceWait {
    pub server_id: String,
    pub server_name: String,
    pub ahead: i64,
}

/// The thread's queued request closest to running, or `None` when none is waiting.
pub fn thread_inference_wait(
    servers: Option<&[InferenceServerQueueSnapshot]>,
    thread_id: &str,
) -> Option<ThreadInferenceWait> {
    let servers = servers?;
    let mut best: Option<ThreadInferenceWait> = None;
    for server in servers {
        let Some(waiting) = server.waiting.as_deref() else {
            continue;
        };
        for entry in waiting {
            if entry.thread_id.as_deref() != Some(thread_id) {
                continue;
            }
            if best
                .as_ref()
                .is_none_or(|current| entry.position < current.ahead)
            {
                best = Some(ThreadInferenceWait {
                    server_id: server.id.clone(),
                    server_name: server.display_name.clone(),
                    ahead: entry.position,
                });
            }
        }
    }
    best
}

pub fn same_thread_inference_wait(
    a: Option<&ThreadInferenceWait>,
    b: Option<&ThreadInferenceWait>,
) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}

/// "Waiting for rtx · 2 ahead"; "next" once nothing is ahead.
pub fn format_thread_inference_wait(wait: &ThreadInferenceWait) -> String {
    let rest = if wait.ahead == 0 {
        "next".to_owned()
    } else {
        format!("{} ahead", wait.ahead)
    };
    format!("Waiting for {} \u{b7} {}", wait.server_name, rest)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn entry(thread_id: Option<&str>, position: i64) -> InferenceGatewayWaitingEntry {
        InferenceGatewayWaitingEntry {
            thread_id: thread_id.map(str::to_owned),
            position,
        }
    }

    fn server(id: &str, waiting: &[(Option<&str>, i64)]) -> InferenceServerQueueSnapshot {
        InferenceServerQueueSnapshot {
            id: id.to_owned(),
            display_name: id.to_owned(),
            waiting: Some(
                waiting
                    .iter()
                    .map(|(thread_id, position)| entry(*thread_id, *position))
                    .collect(),
            ),
        }
    }

    #[test]
    fn finds_the_threads_closest_queued_request() {
        let servers = [server(
            "rtx",
            &[(Some("thread-2"), 0), (None, 1), (Some("thread-1"), 2)],
        )];
        assert_eq!(
            thread_inference_wait(Some(&servers), "thread-1"),
            Some(ThreadInferenceWait {
                server_id: "rtx".to_owned(),
                server_name: "rtx".to_owned(),
                ahead: 2,
            })
        );
        assert_eq!(thread_inference_wait(Some(&servers), "thread-3"), None);
        assert_eq!(thread_inference_wait(None, "thread-1"), None);
    }

    #[test]
    fn reports_the_server_where_the_thread_is_closest_to_running() {
        let servers = [
            server("rtx", &[(Some("thread-1"), 3)]),
            server("spark", &[(Some("thread-1"), 1)]),
        ];
        let wait = thread_inference_wait(Some(&servers), "thread-1");
        assert_eq!(
            wait.map(|value| value.server_name),
            Some("spark".to_owned())
        );
    }

    #[test]
    fn skips_servers_without_a_queue_and_keeps_the_smallest_position() {
        let servers = [
            InferenceServerQueueSnapshot {
                id: "a".to_owned(),
                display_name: "A".to_owned(),
                waiting: Some(vec![entry(Some("t"), 2)]),
            },
            InferenceServerQueueSnapshot {
                id: "b".to_owned(),
                display_name: "B".to_owned(),
                waiting: None,
            },
            InferenceServerQueueSnapshot {
                id: "c".to_owned(),
                display_name: "C".to_owned(),
                waiting: Some(vec![entry(Some("t"), 2), entry(Some("t"), 0)]),
            },
        ];
        assert_eq!(
            thread_inference_wait(Some(&servers), "t"),
            Some(ThreadInferenceWait {
                server_id: "c".to_owned(),
                server_name: "C".to_owned(),
                ahead: 0,
            })
        );
    }

    #[test]
    fn compares_waits() {
        let wait = ThreadInferenceWait {
            server_id: "rtx".to_owned(),
            server_name: "rtx".to_owned(),
            ahead: 2,
        };
        let same = wait.clone();
        let other_name = ThreadInferenceWait {
            server_name: "spark".to_owned(),
            ..wait.clone()
        };
        assert!(same_thread_inference_wait(None, None));
        assert!(same_thread_inference_wait(Some(&wait), Some(&same)));
        assert!(!same_thread_inference_wait(Some(&wait), None));
        assert!(!same_thread_inference_wait(None, Some(&wait)));
        assert!(!same_thread_inference_wait(Some(&wait), Some(&other_name)));
    }

    #[test]
    fn formats_the_wait() {
        let wait = ThreadInferenceWait {
            server_id: "rtx".to_owned(),
            server_name: "rtx".to_owned(),
            ahead: 2,
        };
        assert_eq!(
            format_thread_inference_wait(&wait),
            "Waiting for rtx \u{b7} 2 ahead"
        );
        assert_eq!(
            format_thread_inference_wait(&ThreadInferenceWait {
                ahead: 0,
                ..wait.clone()
            }),
            "Waiting for rtx \u{b7} next"
        );
        assert_eq!(
            format_thread_inference_wait(&ThreadInferenceWait { ahead: 1, ..wait }),
            "Waiting for rtx \u{b7} 1 ahead"
        );
    }
}

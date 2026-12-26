//! Room for one more harness process: the operator's cap, the host's memory, and the idle processes
//! that make way.

use std::sync::{Arc, Mutex};

use super::live_sessions::{LiveSessionEntry, lock};
use super::manager::Manager;
use super::{ADMISSION_RESERVATION_HOLD_MS, HOST_MEMORY_SAMPLE_MS, OnWaitingForCapacity};
use crate::session_admission::{AdmissionInput, HostMemory, admits, estimated_process_bytes};

/// An in-flight open that will start a shared process; later opens in other folders join one.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingShared {
    id: u64,
    instance_id: String,
    cwd: String,
}

#[derive(Debug, Default)]
struct AdmissionState {
    pending_processes: i64,
    reserved_bytes: i64,
    pending_shared: Vec<PendingShared>,
    next_id: u64,
}

/// `hostMemory`. `version` lets a waiting open tell a reading taken after a release from the stale
/// one it decided on.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct HostMemoryReading {
    pub(super) latest: Option<HostMemory>,
    pub(super) version: u64,
}

#[derive(Default)]
pub(super) struct Admission {
    /// `admissionPermit`: one open is decided at a time, over the reading it may take.
    permit: tokio::sync::Mutex<()>,
    /// `admission`. Tickets settle without the permit, as in TypeScript.
    state: Mutex<AdmissionState>,
    host_memory: Mutex<HostMemoryReading>,
}

impl Admission {
    pub(super) fn host_memory(&self) -> HostMemoryReading {
        *lock(&self.host_memory)
    }

    /// `recordHostMemory`
    pub(super) fn record_host_memory(&self, host: HostMemory) {
        let mut reading = lock(&self.host_memory);
        reading.latest = Some(host);
        reading.version += 1;
    }
}

/// `AdmissionTicket`: the room an open holds. Dropping it settles it as not opened.
pub(super) struct AdmissionTicket {
    manager: Arc<Manager>,
    bytes: i64,
    starts_process: bool,
    pending_shared: Option<u64>,
    settled: bool,
}

impl AdmissionTicket {
    /// `settleAdmission(ticket, true)`: the process is no longer pending, and its memory shows up
    /// soon.
    pub(super) fn settle_opened(mut self) {
        self.settle(true);
    }

    fn settle(&mut self, opened: bool) {
        if std::mem::replace(&mut self.settled, true) {
            return;
        }
        {
            let mut admission = lock(&self.manager.admission.state);
            if self.starts_process {
                admission.pending_processes -= 1;
            }
            if let Some(id) = self.pending_shared {
                admission.pending_shared.retain(|pending| pending.id != id);
            }
        }
        let bytes = self.bytes;
        let manager = Arc::clone(&self.manager);
        if opened && bytes > 0 {
            self.manager.fibers.fork(async move {
                manager.sleep(ADMISSION_RESERVATION_HOLD_MS).await;
                manager.drop_admission_reservation(bytes);
            });
        } else {
            manager.drop_admission_reservation(bytes);
        }
    }
}

impl Drop for AdmissionTicket {
    fn drop(&mut self) {
        self.settle(false);
    }
}

/// The input of `admit`.
pub(super) struct AdmitInput {
    pub(super) instance_id: String,
    pub(super) driver: String,
    pub(super) provider_session_id: String,
    pub(super) cwd: String,
    pub(super) supports_shared_processes: bool,
    pub(super) on_waiting: Option<OnWaitingForCapacity>,
}

/// What `tryAdmit` answers.
pub(super) enum Admitted {
    Yes(AdmissionTicket),
    No {
        entries: Vec<LiveSessionEntry>,
        live_processes: i64,
        host: Option<HostMemory>,
    },
}

/// `processKeyOf`
pub(super) fn process_key_of(entry: &LiveSessionEntry) -> String {
    let shared = entry.runtime.shared_process_key();
    shared.unwrap_or_else(|| format!("session:{}", entry.runtime.provider_session_id))
}

impl Manager {
    fn drop_admission_reservation(&self, bytes: i64) {
        lock(&self.admission.state).reserved_bytes -= bytes;
        self.signal_capacity();
    }

    /// `readHostMemory`
    pub(super) async fn read_host_memory(&self) -> Option<HostMemory> {
        let host_resources = self.services.host_resources.as_ref()?;
        host_resources.read().await.ok()
    }

    /// `tryAdmit`: reserves room for one more harness process, or answers why not.
    pub(super) async fn try_admit(
        self: &Arc<Self>,
        input: &AdmitInput,
        ignore_memory: bool,
        freed_bytes: i64,
    ) -> Admitted {
        let _permit = self.admission.permit.lock().await;
        let entries = self.sessions.values();
        // Ask the live runtimes' pool whether this open reuses a process: same launch config, this
        // folder not already held, and room under its per-process session limit. An in-flight
        // shared process takes later opens too, so a cold burst reserves it once.
        let joins_live_process = entries.iter().any(|entry| {
            let shares = |entry: &LiveSessionEntry| {
                (entry.runtime).with(|runtime| runtime.will_share_process_with(&input.cwd))
            };
            entry.runtime.instance_id == input.instance_id && shares(entry).flatten() == Some(true)
        });
        let mut live: Vec<String> = entries.iter().map(process_key_of).collect();
        live.sort_unstable();
        live.dedup();
        let live_count = i64::try_from(live.len()).unwrap_or(i64::MAX);
        // Counted together with `entries`: an open that settles during the reading below would be in
        // neither.
        let (joins_pending_process, pending_processes) = {
            let admission = lock(&self.admission.state);
            let joins = admission.pending_shared.iter().any(|pending| {
                pending.instance_id == input.instance_id && pending.cwd != input.cwd
            });
            (joins, admission.pending_processes)
        };
        let joins_shared_process = joins_live_process || joins_pending_process;
        let candidate_bytes = if joins_shared_process {
            0
        } else {
            estimated_process_bytes(&input.driver)
        };
        let live_processes = live_count + pending_processes;
        let mut host = (self.admission.host_memory().latest).filter(|_| !ignore_memory);
        // With another open pending or live, the background sampler may not have run yet. Take a
        // reading instead of admitting the whole cold burst for free.
        if host.is_none() && !ignore_memory && (!entries.is_empty() || pending_processes > 0) {
            host = self.read_host_memory().await;
            if let Some(host) = host {
                self.admission.record_host_memory(host);
            }
        }
        let mut admission = lock(&self.admission.state);
        let admitted = admits(&AdmissionInput {
            host,
            live_processes,
            reserved_bytes: admission.reserved_bytes,
            candidate_bytes,
            freed_bytes: Some(freed_bytes),
            max_live_processes: self.max_live_sessions,
            floor_bytes: None,
        });
        if !admitted {
            return Admitted::No {
                entries,
                live_processes,
                host,
            };
        }
        admission.reserved_bytes += candidate_bytes;
        let mut pending_shared = None;
        if !joins_shared_process {
            admission.pending_processes += 1;
            if input.supports_shared_processes {
                admission.next_id += 1;
                let id = admission.next_id;
                admission.pending_shared.push(PendingShared {
                    id,
                    instance_id: input.instance_id.clone(),
                    cwd: input.cwd.clone(),
                });
                pending_shared = Some(id);
            }
        }
        Admitted::Yes(AdmissionTicket {
            manager: Arc::clone(self),
            bytes: candidate_bytes,
            starts_process: !joins_shared_process,
            pending_shared,
            settled: false,
        })
    }

    /// `admit`: opening a harness waits until memory (and the operator's process cap) allows
    /// another process. While it waits, it releases idle processes least recently active first; a
    /// session with a turn in flight or pinned background work is never evicted. The open that
    /// calls this drops it at an interrupt.
    pub(super) async fn admit(self: &Arc<Self>, input: AdmitInput) -> AdmissionTicket {
        match self.try_admit(&input, false, 0).await {
            Admitted::Yes(ticket) => ticket,
            Admitted::No { .. } => todo!("X198: admit"),
        }
    }

    /// `releaseProcess`: releases one idle process group unless a session gained work since the
    /// snapshot, and answers whether it released any.
    async fn release_process(self: &Arc<Self>, group: &[LiveSessionEntry], detail: &str) -> bool {
        let _ = (group, detail);
        todo!("X198: release_process")
    }

    /// `sampleHostMemory`: under memory pressure idle harnesses go right away instead of after
    /// their idle timeout.
    async fn sample_host_memory(self: &Arc<Self>) {
        if self.sessions.values().is_empty() {
            return;
        }
        todo!("X198: sample_host_memory")
    }

    /// Samples in the background while harnesses run: a reading takes a moment, and opens must not
    /// wait on it.
    pub(super) fn start_host_memory_sampler(self: &Arc<Self>) {
        if self.services.host_resources.is_none() {
            return;
        }
        let manager = Arc::clone(self);
        self.fibers.fork(async move {
            loop {
                manager.sample_host_memory().await;
                manager.sleep(HOST_MEMORY_SAMPLE_MS).await;
            }
        });
    }
}

//! Room for one more harness process: the operator's cap, the host's memory, and the idle processes
//! that make way.

use std::sync::{Arc, Mutex};

use super::live_sessions::{LiveSessionEntry, OrderedMap, lock};
use super::manager::Manager;
use super::release_entry::ReleaseEntryInput;
use super::{
    ADMISSION_MEMORY_MAX_WAIT_MS, ADMISSION_RECHECK_MS, ADMISSION_RESERVATION_HOLD_MS,
    EVICTION_GRACE_MS, HOST_MEMORY_SAMPLE_MS, OnWaitingForCapacity, ProviderSessionReleaseReason,
};
use crate::session_admission::{
    AdmissionInput, HostMemory, admits, estimated_process_bytes, under_memory_pressure,
};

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

/// `processBytesFreedBy`: memory a released process group actually frees. A shared harness stays
/// up for its idle period, so releasing it frees nothing yet.
fn process_bytes_freed_by(group: &[LiveSessionEntry]) -> i64 {
    match group.first() {
        Some(entry) if entry.runtime.shared_process_key().is_none() => {
            estimated_process_bytes(&entry.runtime.driver)
        }
        _ => 0,
    }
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

    /// `isEvictable`
    fn is_evictable(entry: &LiveSessionEntry, now_ms: i64) -> bool {
        entry.busy_turns.is_empty()
            && entry.pinned_since_ms.is_none()
            && now_ms - entry.idle.active_at_ms() >= EVICTION_GRACE_MS
    }

    /// `idleProcesses`: least recently active first. A shared process is idle only when all its
    /// sessions are, and its last activity is that of its most recently active session.
    fn idle_processes(entries: &[LiveSessionEntry], now_ms: i64) -> Vec<Vec<LiveSessionEntry>> {
        let mut groups = OrderedMap::<Vec<LiveSessionEntry>>::default();
        for entry in entries {
            let key = process_key_of(entry);
            match groups.get_mut(&key) {
                Some(group) => group.push(entry.clone()),
                None => {
                    groups.insert(&key, vec![entry.clone()]);
                }
            }
        }
        let mut idle: Vec<Vec<LiveSessionEntry>> = (groups.values())
            .filter(|group| {
                let mut members = group.iter();
                members.all(|entry| Self::is_evictable(entry, now_ms))
            })
            .cloned()
            .collect();
        idle.sort_by_cached_key(|group| group.iter().map(|entry| entry.idle.active_at_ms()).max());
        idle
    }

    /// `hasNoPendingWork`: evicting would cut off background work, or a child whose archive has not
    /// happened yet.
    async fn has_no_pending_work(&self, group: &[LiveSessionEntry]) -> bool {
        let mut none = true;
        for entry in group {
            none &= !self.has_pending_work_for_release(entry).await;
        }
        none
    }

    /// `admit`: opening a harness waits until memory (and the operator's process cap) allows
    /// another process. While it waits, it releases idle processes least recently active first; a
    /// session with a turn in flight or pinned background work is never evicted. The open that
    /// calls this drops it at an interrupt.
    pub(super) async fn admit(self: &Arc<Self>, mut input: AdmitInput) -> AdmissionTicket {
        let started_at_ms = self.now();
        let mut notified = false;
        // Memory a release this open made is not in the reading yet; count it until a new sample.
        let mut freed_bytes = 0;
        let mut released_at_version = None;
        let mut seen_version = self.admission.host_memory().version;
        loop {
            let version = self.admission.host_memory().version;
            if version != seen_version {
                // A reading taken after the release already leaves that process out.
                seen_version = version;
                freed_bytes = 0;
                released_at_version = None;
            }
            let mut latch = self.capacity_latch();
            let waited_ms = self.now() - started_at_ms;
            let ignore_memory = waited_ms >= ADMISSION_MEMORY_MAX_WAIT_MS;
            let (entries, live_processes, host) =
                match self.try_admit(&input, ignore_memory, freed_bytes).await {
                    Admitted::Yes(ticket) => {
                        if notified {
                            tracing::info!(
                                provider_session_id = input.provider_session_id,
                                waited_ms,
                                ignored_memory = ignore_memory,
                                "orchestration-v2.driver-session.capacity-granted"
                            );
                        }
                        return ticket;
                    }
                    Admitted::No {
                        entries,
                        live_processes,
                        host,
                    } => (entries, live_processes, host),
                };
            // Release at most one idle process per reading: until a new sample arrives, another
            // release would be decided on the same stale reading and could cascade.
            if released_at_version != Some(self.admission.host_memory().version) {
                // One that gained work since the snapshot is kept, and the next is considered.
                for group in Self::idle_processes(&entries, self.now()) {
                    let detail = "Released to make room for another provider session.";
                    if self.release_process(&group, detail).await {
                        freed_bytes += process_bytes_freed_by(&group);
                        released_at_version = Some(self.admission.host_memory().version);
                        break;
                    }
                }
                if released_at_version.is_some() {
                    continue;
                }
            }
            if !notified {
                notified = true;
                tracing::warn!(
                    provider_session_id = input.provider_session_id,
                    live_processes,
                    max_live_sessions = self.max_live_sessions,
                    available_memory_bytes = host.map(|host| host.available_memory_bytes),
                    "orchestration-v2.driver-session.waiting-for-capacity"
                );
                if let Some(on_waiting) = input.on_waiting.take() {
                    on_waiting().await;
                }
            }
            let _ = self.within(ADMISSION_RECHECK_MS, latch.changed()).await;
        }
    }

    /// `releaseProcess`: releases one idle process group unless a session gained work since the
    /// snapshot, and answers whether it released any.
    async fn release_process(self: &Arc<Self>, group: &[LiveSessionEntry], detail: &str) -> bool {
        if !self.has_no_pending_work(group).await {
            return false;
        }
        let mut released = false;
        for entry in group {
            // Closing can take up to 30 s per session, so each one is probed again and guarded by
            // its own idle generation.
            let generation = entry.idle.generation();
            if self.has_pending_work_for_release(entry).await {
                continue;
            }
            released = true;
            self.archive_idle_threads_for_release(entry).await;
            let provider_session_id = &entry.runtime.provider_session_id;
            let release = self.release_entry(ReleaseEntryInput {
                detail: Some(detail.to_owned()),
                only_if_idle_generation: Some(generation),
                ..ReleaseEntryInput::new(
                    provider_session_id,
                    ProviderSessionReleaseReason::IdleTimeout,
                )
            });
            if let Err(error) = release.await {
                tracing::warn!(
                    provider_session_id,
                    cause = ?error.to_cause(),
                    "orchestration-v2.driver-session.capacity-release-failed"
                );
            }
        }
        released
    }

    /// `sampleHostMemory`: under memory pressure idle harnesses go right away instead of after
    /// their idle timeout.
    async fn sample_host_memory(self: &Arc<Self>) {
        let entries = self.sessions.values();
        if entries.is_empty() {
            return;
        }
        let host = self.read_host_memory().await;
        if let Some(host) = host {
            self.admission.record_host_memory(host);
        }
        if !under_memory_pressure(host.as_ref()) {
            return;
        }
        let mut idle = Vec::new();
        for group in Self::idle_processes(&entries, self.now()) {
            if self.has_no_pending_work(&group).await {
                idle.push(group);
            }
        }
        if idle.is_empty() {
            return;
        }
        tracing::warn!(
            available_memory_bytes = host.map(|host| host.available_memory_bytes),
            processes = idle.len(),
            "orchestration-v2.driver-session.memory-pressure-release"
        );
        for group in idle {
            let detail = "Released because the host is low on memory.";
            self.release_process(&group, detail).await;
        }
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

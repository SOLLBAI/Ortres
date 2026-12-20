/**
 * Light draft: client state store (threads, projects, streams) for native app.
 * Refs #1457, depends on B1 #1456 connection layer.
 *
 * Goals from #1457:
 * - One state store fed by RPC streams, paging, no full-table loads
 * - Unit tests on recorded fixtures (future)
 *
 * This is NOT full implementation; light version mapping JS client-runtime -> Rust design.
 *
 * Current JS patterns (web/mobile):
 * - packages/client-runtime/src/state/threads.ts -> EnvironmentThreadState via Effect subscription to ORCHESTRATION_V2_WS_METHODS.subscribeThread
 * - Bounded snapshots + history cursor (encodeThreadHistoryCursor) + trimLiveWindow
 * - Projects: createEnvironmentProjectAtoms from catalog + snapshot
 * - Streams: threadStream state, orchestrated replay
 *
 * Proposed native (Rust) draft:
 * - crate ortres-client: add modules thread_store.rs, project_store.rs, stream_coordinator.rs
 * - Store = BTreeMap<(envId, threadId), ThreadRecord> + paging meta
 * - Paging: keep PARTIAL_TIMELINE_LIVE_WINDOW_ITEMS, hasMoreHistory, historyCursor
 * - No full table: load via afterSequence + HTTP fallback for older pages (like fetchEnvironmentThreadHistoryPage)
 * - Sync with ortresd: B1 connection gives authenticated ws + reconnect + clock; B2 consumes events
 */

export type DraftThreadId = string;
export type DraftEnvId = string;

export interface DraftHistoryMeta {
  historyCursor: string | null;
  hasMoreHistory: boolean;
  latestLocalTurnOrdinal: number | null;
  loading: boolean;
  expanded: boolean;
}

export interface DraftThreadRecord {
  envId: DraftEnvId;
  threadId: DraftThreadId;
  sequence: number;
  projection: unknown; // OrchestrationV2ThreadProjection equivalent
  history: DraftHistoryMeta;
  status: "live" | "cached" | "synchronizing" | "deleted" | "empty";
}

export interface DraftProjectRecord {
  projectId: string;
  envId: DraftEnvId;
  title: string;
  path?: string;
}

/**
 * Light draft store - in-memory, single-thread safe pattern for RN.
 * Real Rust version will use BTreeMap + RwLock + channel events.
 */
export class LightThreadStore {
  private threads = new Map<string, DraftThreadRecord>();
  private projects = new Map<string, DraftProjectRecord>();

  private key(envId: string, threadId: string): string {
    return `${envId}:${threadId}`;
  }

  upsertThread(record: DraftThreadRecord): void {
    const k = this.key(record.envId, record.threadId);
    const existing = this.threads.get(k);
    // Respect sequence monotonicity: ignore stale events (like threads.ts applyEventsLocked)
    if (existing && record.sequence <= existing.sequence) return;
    this.threads.set(k, record);
  }

  getThread(envId: string, threadId: string): DraftThreadRecord | undefined {
    return this.threads.get(this.key(envId, threadId));
  }

  listByEnv(envId: string): DraftThreadRecord[] {
    const out: DraftThreadRecord[] = [];
    for (const r of this.threads.values()) if (r.envId === envId) out.push(r);
    return out.sort((a, b) => b.sequence - a.sequence);
  }

  upsertProject(p: DraftProjectRecord): void {
    this.projects.set(p.projectId, p);
  }

  listProjects(envId?: string): DraftProjectRecord[] {
    const all = [...this.projects.values()];
    return envId ? all.filter((p) => p.envId === envId) : all;
  }

  // Paging simulation: returns page cursor + hasMore
  page(envId: string, cursor: string | null, limit = 20): { items: DraftThreadRecord[]; nextCursor: string | null; hasMore: boolean } {
    const all = this.listByEnv(envId);
    const start = cursor ? Number.parseInt(cursor, 10) : 0;
    const slice = all.slice(start, start + limit);
    const hasMore = start + limit < all.length;
    return { items: slice, nextCursor: hasMore ? String(start + limit) : null, hasMore };
  }
}

/**
 * Design checklist for Rust crate (to be implemented in B2 full PRs):
 *
 * 1) crates/ortres-client/src/thread_store.rs
 *   - struct ThreadStore { map: BTreeMap<(EnvId, ThreadId), ThreadRecord>, history: BTreeMap<...> }
 *   - apply_event(seq check, trim live window if > PARTIAL_TIMELINE_LIVE_WINDOW_ITEMS)
 *   - persist only when shouldPersistThread (no active run, not expanded)
 *
 * 2) crates/ortres-client/src/project_store.rs
 *   - project list from catalog Value atom equivalent, egui state sync
 *
 * 3) crates/ortres-client/src/stream_coordinator.rs
 *   - consumes ws subscribeThread stream (from B1 connection)
 *   - replay with afterSequence on reconnect
 *   - bounded snapshot support
 *   - unit tests on recorded fixtures (jsonl of events)
 *
 * 4) crates/ortres-client/src/state_types.rs
 *   - thread/project/projection type definitions mirroring @ortres/contracts
 *
 * Verify:
 * - cargo test -p ortres-client --lib thread_store
 * - vp test run packages/client-runtime/src/state/threads.test.ts (for JS parity)
 */

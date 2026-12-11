import { describe, expect, it } from "vite-plus/test";

import type { AgentsWorkspaceState, WorkspaceMessage } from "./types";
import { seedWorkspace } from "./workspaceData";
import {
  createWorkspaceLocalStore,
  diffWorkspaceSlices,
  legacyStorageKey,
  workspaceSlices,
  type WorkspaceSliceBackend,
} from "./workspaceLocalStore";

function memoryBackend() {
  const rows = new Map<string, Map<string, unknown>>();
  const writes: Array<{ puts: string[]; deletes: string[] }> = [];
  let failWrites = false;
  const backend: WorkspaceSliceBackend = {
    readAll: async (projectId) => new Map(rows.get(projectId) ?? []),
    write: async (projectId, puts, deletes) => {
      if (failWrites) return false;
      writes.push({ puts: [...puts.keys()], deletes: [...deletes] });
      const project = rows.get(projectId) ?? new Map<string, unknown>();
      for (const key of deletes) project.delete(key);
      // IndexedDB stores a structured clone, never the live object.
      for (const [key, value] of puts) project.set(key, structuredClone(value));
      rows.set(projectId, project);
      return true;
    },
    clear: async (projectId) => {
      rows.delete(projectId);
    },
  };
  return {
    backend,
    rows,
    writes,
    failNextWrites: () => {
      failWrites = true;
    },
  };
}

function memoryStorage() {
  const items = new Map<string, string>();
  return {
    items,
    getItem: (key: string) => items.get(key) ?? null,
    setItem: (key: string, value: string) => {
      items.set(key, value);
    },
    removeItem: (key: string) => {
      items.delete(key);
    },
  };
}

function message(id: string): WorkspaceMessage {
  return { id, role: "user", text: id, at: "2026-12-09T10:00:00.000Z" };
}

function withMessage(
  state: AgentsWorkspaceState,
  conversationId: string,
  id: string,
): AgentsWorkspaceState {
  return {
    ...state,
    messages: {
      ...state.messages,
      [conversationId]: [...(state.messages[conversationId] ?? []), message(id)],
    },
    updatedAt: `2026-12-09T10:00:0${id.length}.000Z`,
  };
}

describe("workspace slices", () => {
  it("writes only the slices that changed since the last save", () => {
    const state = seedWorkspace("project", "/repo");
    const teamId = state.groups[0]!.id;
    const before = workspaceSlices(state);
    const next = withMessage(state, teamId, "m1");
    const { puts, deletes } = diffWorkspaceSlices(before, workspaceSlices(next));
    expect([...puts.keys()].toSorted()).toEqual(["head", `messages/${teamId}`]);
    expect(deletes).toEqual([]);
  });

  it("deletes the slice of a conversation that no longer exists", () => {
    const state = withMessage(seedWorkspace("project", "/repo"), "other", "m1");
    const { other: _other, ...messages } = state.messages;
    const { puts, deletes } = diffWorkspaceSlices(
      workspaceSlices(state),
      workspaceSlices({ ...state, messages }),
    );
    expect([...puts.keys()]).toEqual([]);
    expect(deletes).toEqual(["messages/other"]);
  });
});

describe("the browser copy of a team workspace", () => {
  it("starts a new project empty, with no sample team", async () => {
    const memory = memoryBackend();
    const storage = memoryStorage();
    const store = createWorkspaceLocalStore({ backend: memory.backend, storage: () => storage });
    const loaded = await store.load("new-project", "/repo");
    expect(loaded.localCopy).toBe(false);
    expect(loaded.state.projectId).toBe("new-project");
    expect(loaded.state.agents).toEqual([]);
    expect(loaded.state.groups).toEqual([]);
    expect(loaded.state.messages).toEqual({});
  });

  it("saves by slice and reloads the same workspace with its pending flag", async () => {
    const memory = memoryBackend();
    const storage = memoryStorage();
    const store = createWorkspaceLocalStore({ backend: memory.backend, storage: () => storage });
    const state = seedWorkspace("project", "/repo");
    const teamId = state.groups[0]!.id;

    await store.save(state);
    store.markPending("project", true);
    const next = withMessage(state, teamId, "m1");
    await store.save(next);
    expect(memory.writes[1]?.puts.toSorted()).toEqual(["head", `messages/${teamId}`]);
    // Saving the same state again writes nothing.
    await store.save(next);
    expect(memory.writes).toHaveLength(2);

    const reloaded = await createWorkspaceLocalStore({
      backend: memory.backend,
      storage: () => storage,
    }).load("project", "/repo");
    expect(reloaded.localCopy).toBe(true);
    expect(reloaded.pendingLocalEdits).toBe(true);
    expect(reloaded.state).toEqual({ ...next, groupRequests: [] });
    expect(storage.items.has(legacyStorageKey("project"))).toBe(false);
  });

  it("moves the old localStorage copy over once and keeps its pending edits", async () => {
    const memory = memoryBackend();
    const storage = memoryStorage();
    const legacy = withMessage(seedWorkspace("project", "/repo"), "team", "from-local");
    storage.setItem(legacyStorageKey("project"), JSON.stringify(legacy));
    storage.setItem(`${legacyStorageKey("project")}:pending`, "1");

    const store = createWorkspaceLocalStore({ backend: memory.backend, storage: () => storage });
    const migrated = await store.load("project", "/repo");
    expect(migrated.localCopy).toBe(true);
    expect(migrated.pendingLocalEdits).toBe(true);
    expect(migrated.state.messages.team?.map((entry) => entry.id)).toEqual(["from-local"]);
    expect(storage.items.has(legacyStorageKey("project"))).toBe(false);
    expect(memory.rows.get("project")?.has("messages/team")).toBe(true);

    // The next open reads IndexedDB; the legacy copy is gone and is not read again.
    storage.setItem(legacyStorageKey("project"), JSON.stringify(seedWorkspace("project", "/x")));
    const second = await createWorkspaceLocalStore({
      backend: memory.backend,
      storage: () => storage,
    }).load("project", "/repo");
    expect(second.state.messages.team?.map((entry) => entry.id)).toEqual(["from-local"]);
  });

  it("drops the copy when a write fails, so an old copy cannot replace the server's", async () => {
    const memory = memoryBackend();
    const storage = memoryStorage();
    const store = createWorkspaceLocalStore({ backend: memory.backend, storage: () => storage });
    const state = seedWorkspace("project", "/repo");
    await store.save(state);
    store.markPending("project", true);

    memory.failNextWrites();
    await store.save({ ...state, updatedAt: "2026-12-09T11:00:00.000Z" });

    const loaded = await store.load("project", "/repo");
    expect(loaded.localCopy).toBe(false);
    expect(loaded.pendingLocalEdits).toBe(false);
  });

  it("opens the starter team when IndexedDB is unavailable, ignoring a stale legacy copy", async () => {
    const storage = memoryStorage();
    storage.setItem(legacyStorageKey("project"), JSON.stringify(seedWorkspace("project", "/x")));
    storage.setItem(`${legacyStorageKey("project")}:pending`, "1");
    const loaded = await createWorkspaceLocalStore({ backend: null, storage: () => storage }).load(
      "project",
      "/repo",
    );
    expect(loaded.localCopy).toBe(false);
    expect(loaded.pendingLocalEdits).toBe(false);
  });
});

import type { Atom, AtomRegistry } from "effect/reactivity";

/**
 * Registry internals that idle-TTL eviction needs. `AtomRegistry` exposes no way to drop a node
 * before its timer fires, so these are read off the implementation and checked at runtime; the
 * tests fail if an Effect upgrade renames them.
 */
interface IdleNode {
  readonly atom: Atom.Atom<unknown>;
  readonly canBeRemoved: boolean;
}

interface IdleRegistryInternals {
  readonly defaultIdleTTL: number | undefined;
  readonly nodeTimeoutBucket: Map<IdleNode, number>;
  readonly atomHasTtl: (atom: Atom.Atom<unknown>) => boolean;
  readonly removeNodeTimeout: (node: IdleNode) => void;
  readonly removeIdleNode: (node: IdleNode) => void;
}

function idleInternals(registry: AtomRegistry.AtomRegistry): IdleRegistryInternals | null {
  const candidate = registry as unknown as Partial<IdleRegistryInternals>;
  return candidate.nodeTimeoutBucket instanceof Map &&
    typeof candidate.atomHasTtl === "function" &&
    typeof candidate.removeNodeTimeout === "function" &&
    typeof candidate.removeIdleNode === "function"
    ? (candidate as IdleRegistryInternals)
    : null;
}

function idleNodes(
  registry: AtomRegistry.AtomRegistry,
  internals: IdleRegistryInternals,
): ReadonlyArray<IdleNode> {
  const nodes: Array<IdleNode> = [];
  for (const node of registry.getNodes().values() as Iterable<IdleNode>) {
    if (node.canBeRemoved && internals.atomHasTtl.call(registry, node.atom)) nodes.push(node);
  }
  return nodes;
}

/** A pass can free a parent that waits on its own TTL, so passes repeat; this bounds a cycle. */
const MAX_EVICTION_PASSES = 64;

/**
 * Drops every idle atom that is only waiting out its idle TTL, as if each TTL had ended now.
 * Mounted atoms and `keepAlive` atoms stay. A memory-pressure signal calls this to turn warm
 * data cold at once. Returns how many atoms were dropped.
 */
export function evictIdleAtoms(registry: AtomRegistry.AtomRegistry): number {
  const internals = idleInternals(registry);
  if (internals === null) return 0;
  let evicted = 0;
  for (let pass = 0; pass < MAX_EVICTION_PASSES; pass += 1) {
    const nodes = idleNodes(registry, internals);
    if (nodes.length === 0) break;
    for (const node of nodes) {
      internals.removeNodeTimeout.call(registry, node);
      if (!node.canBeRemoved) continue;
      internals.removeIdleNode.call(registry, node);
      evicted += 1;
    }
  }
  return evicted;
}

export interface WarmAtomEntry {
  /** The atom's label, or null for an unlabelled atom. */
  readonly label: string | null;
  readonly idleTtlMs: number;
  /** When its TTL timer drops it, rounded up to the registry's timer resolution. */
  readonly expiresAt: number;
}

/** Idle atoms held for their TTL, soonest to expire first. */
export function listWarmAtoms(registry: AtomRegistry.AtomRegistry): ReadonlyArray<WarmAtomEntry> {
  const internals = idleInternals(registry);
  if (internals === null) return [];
  const entries: Array<WarmAtomEntry> = [];
  for (const [node, expiresAt] of internals.nodeTimeoutBucket) {
    entries.push({
      label: node.atom.label?.[0] ?? null,
      idleTtlMs: node.atom.idleTTL ?? internals.defaultIdleTTL ?? 0,
      expiresAt,
    });
  }
  entries.sort((left, right) => left.expiresAt - right.expiresAt);
  return entries;
}

/** How many atoms the registry holds, mounted or warm. */
export function countRegistryAtoms(registry: AtomRegistry.AtomRegistry): number {
  return registry.getNodes().size;
}

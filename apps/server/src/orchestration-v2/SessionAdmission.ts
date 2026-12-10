/**
 * Memory-aware admission for harness processes. A new provider session may start a process only
 * when the host keeps a free-memory floor after paying that process's estimated cost; otherwise
 * the open waits until a session is released or goes idle (and is evicted).
 */

const MiB = 1024 * 1024;

/**
 * Resident memory of one idle harness process, measured on Windows. Sessions on a shared process
 * (`sharedProcessKey`) pay this once.
 */
const MEASURED_PROCESS_BYTES: Readonly<Record<string, number>> = {
  opencode: 1100 * MiB,
  acpRegistry: 320 * MiB,
  kiro: 320 * MiB,
  grok: 320 * MiB,
  fx: 320 * MiB,
  cursor: 320 * MiB,
};
const DEFAULT_PROCESS_BYTES = 512 * MiB;

/** The desktop's `critical` memory level: admission keeps at least this share free. */
const FREE_MEMORY_FLOOR_RATIO = 0.07;
/** The desktop's `elevated` memory level: idle sessions are released right away below it. */
const MEMORY_PRESSURE_RATIO = 0.15;

export const estimatedProcessBytes = (driver: string): number =>
  MEASURED_PROCESS_BYTES[driver] ?? DEFAULT_PROCESS_BYTES;

export interface HostMemory {
  readonly availableMemoryBytes: number;
  readonly totalMemoryBytes: number;
}

export interface AdmissionInput {
  /** Null when host memory cannot be read: only the process cap applies. */
  readonly host: HostMemory | null;
  /** Live harness processes, counting a shared process once. */
  readonly liveProcesses: number;
  /** Opens admitted but not yet resident, so their memory is not in the host reading yet. */
  readonly reservedBytes: number;
  /** Zero when the session joins a live shared process. */
  readonly candidateBytes: number;
  /**
   * Memory a release already made room for that the current reading may still count as used.
   * A process that outlives its release (a shared server in its idle period) contributes nothing.
   */
  readonly freedBytes?: number;
  /** Operator cap on live processes; 0 is no cap. */
  readonly maxLiveProcesses: number;
  readonly floorBytes?: number;
}

export function admits(input: AdmissionInput): boolean {
  // The process cap applies before the zero-byte shortcut: a candidate that starts a process
  // must fit the cap. A candidate that joins a live process adds none, so the cap allows it.
  if (
    input.candidateBytes > 0 &&
    input.maxLiveProcesses > 0 &&
    input.liveProcesses >= input.maxLiveProcesses
  ) {
    return false;
  }
  if (input.candidateBytes === 0) return true;
  // One harness always runs, so a small or busy machine still makes progress.
  if (input.host === null || (input.liveProcesses === 0 && input.reservedBytes === 0)) return true;
  const floor = input.floorBytes ?? input.host.totalMemoryBytes * FREE_MEMORY_FLOOR_RATIO;
  const freedBytes = input.freedBytes ?? 0;
  return (
    input.host.availableMemoryBytes + freedBytes - input.reservedBytes - input.candidateBytes >=
    floor
  );
}

export function underMemoryPressure(host: HostMemory | null): boolean {
  return (
    host !== null &&
    host.totalMemoryBytes > 0 &&
    host.availableMemoryBytes < host.totalMemoryBytes * MEMORY_PRESSURE_RATIO
  );
}

/**
 * Available-memory figures that include what the kernel can reclaim at once.
 * `os.freemem()` leaves file cache and inactive pages out on Linux and macOS,
 * so it reads a few percent of RAM on a healthy machine there.
 */

/** Parses `vm_stat` output: free + inactive + speculative pages, in bytes. */
export function darwinAvailableMemory(output: string): number | null {
  const pageSize = /page size of (\d+) bytes/.exec(output)?.[1];
  const free = /^Pages free:\s+(\d+)\./m.exec(output)?.[1];
  const inactive = /^Pages inactive:\s+(\d+)\./m.exec(output)?.[1];
  const speculative = /^Pages speculative:\s+(\d+)\./m.exec(output)?.[1];
  if (!pageSize || !free || !inactive || !speculative) return null;
  // vm_stat excludes speculative from free; add it once, without overlapping purgeable pages.
  const available = (Number(free) + Number(inactive) + Number(speculative)) * Number(pageSize);
  return Number.isSafeInteger(available) && Number(pageSize) > 0 ? available : null;
}

/** Parses `/proc/meminfo`: MemAvailable in bytes, or null without the line. */
export function linuxMemAvailableBytes(meminfo: string): number | null {
  const available = /^MemAvailable:\s+(\d+)\s+kB$/m.exec(meminfo)?.[1];
  return available === undefined ? null : Number(available) * 1024;
}

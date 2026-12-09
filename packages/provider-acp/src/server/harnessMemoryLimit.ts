import * as NodeOS from "node:os";

/**
 * The native resource monitor's `supervise` mode bounds one harness and every tool it
 * starts (Windows Job Object, Unix polled tree kill); `0` bytes disables the cap.
 */

export const DEFAULT_HARNESS_MEMORY_LIMIT_BYTES = 6 * 1024 ** 3;

/**
 * The default cap: half the machine's memory, at least 6 GiB. One harness process serves every
 * session of a team, with the builds and tests its members run, so a fixed 6 GiB killed them all.
 */
export function defaultHarnessMemoryLimitBytes(totalBytes: number = NodeOS.totalmem()): number {
  return Math.max(DEFAULT_HARNESS_MEMORY_LIMIT_BYTES, Math.floor(totalBytes / 2));
}

/** `0` disables the cap; an invalid value falls back to the default. */
export function harnessMemoryLimitBytes(env: NodeJS.ProcessEnv, totalBytes?: number): number {
  const raw = env.T3_HARNESS_MEMORY_LIMIT_BYTES?.trim();
  if (raw === "0") return 0;
  const parsed = raw === undefined || raw === "" ? Number.NaN : Number(raw);
  return Number.isSafeInteger(parsed) && parsed > 0
    ? parsed
    : defaultHarnessMemoryLimitBytes(totalBytes);
}

export interface MemoryLimitedCommand {
  readonly command: string;
  readonly args: ReadonlyArray<string>;
}

export function wrapCommandForHarnessMemoryLimit(input: {
  readonly supervisorPath: string | undefined;
  readonly limitBytes: number;
  readonly parentPid: number;
  readonly command: string;
  readonly args: ReadonlyArray<string>;
}): MemoryLimitedCommand | null {
  if (
    input.supervisorPath === undefined ||
    input.supervisorPath.trim() === "" ||
    input.limitBytes <= 0
  ) {
    return null;
  }
  return {
    command: input.supervisorPath,
    args: [
      "supervise",
      "--limit-bytes",
      String(input.limitBytes),
      "--parent-pid",
      String(input.parentPid),
      "--",
      input.command,
      ...input.args,
    ],
  };
}

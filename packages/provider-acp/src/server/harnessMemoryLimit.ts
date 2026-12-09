/**
 * The native resource monitor's `supervise` mode bounds one harness and every tool it
 * starts (Windows Job Object, Unix polled tree kill); `0` bytes disables the cap.
 */

export const DEFAULT_HARNESS_MEMORY_LIMIT_BYTES = 6 * 1024 ** 3;

/** `0` disables the cap; an invalid value falls back to the default. */
export function harnessMemoryLimitBytes(env: NodeJS.ProcessEnv): number {
  const raw = env.T3_HARNESS_MEMORY_LIMIT_BYTES?.trim();
  if (raw === "0") return 0;
  const parsed = raw === undefined || raw === "" ? Number.NaN : Number(raw);
  return Number.isSafeInteger(parsed) && parsed > 0 ? parsed : DEFAULT_HARNESS_MEMORY_LIMIT_BYTES;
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

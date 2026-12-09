/**
 * The native resource monitor's `supervise` mode bounds one harness and every tool it
 * starts (Windows Job Object, Unix polled tree kill). It is off unless
 * `T3_HARNESS_MEMORY_LIMIT_BYTES` names a byte count: one harness serves a whole team, so a cap
 * stops every member at once.
 */
export function harnessMemoryLimitBytes(env: NodeJS.ProcessEnv): number {
  const raw = env.T3_HARNESS_MEMORY_LIMIT_BYTES?.trim();
  const parsed = raw === undefined || raw === "" ? Number.NaN : Number(raw);
  return Number.isSafeInteger(parsed) && parsed > 0 ? parsed : 0;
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

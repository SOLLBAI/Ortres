// @effect-diagnostics nodeBuiltinImport:off - Windows process queries run through PowerShell and taskkill.
import * as NodeChildProcess from "node:child_process";
import * as NodeUtil from "node:util";

import * as Effect from "effect/Effect";
import * as Schema from "effect/Schema";

const exec = NodeUtil.promisify(NodeChildProcess.execFile);

/** What Windows reports about the process that owns the home and about its parent. */
export interface WindowsOwnerProcess {
  readonly executablePath: string | null;
  readonly commandLine: string | null;
  /** FILETIME (100 ns since 1601), so start order can be compared. */
  readonly createdAt: number | null;
  readonly parent: {
    readonly executablePath: string | null;
    readonly createdAt: number | null;
  } | null;
}

export class DesktopWindowsBackendRecoveryError extends Schema.TaggedError<DesktopWindowsBackendRecoveryError>()(
  "DesktopWindowsBackendRecoveryError",
  { operation: Schema.String, cause: Schema.Defect() },
) {
  override get message() {
    return `Could not ${this.operation} the server owning the Ortres home.`;
  }
}

const NullableNumber = Schema.NullOr(Schema.Number);
const NullableString = Schema.NullOr(Schema.String);
const decodeOwnerProcess = Schema.decodeUnknownEffect(
  Schema.fromJsonString(
    Schema.NullOr(
      Schema.Struct({
        executablePath: NullableString,
        commandLine: NullableString,
        createdAt: NullableNumber,
        parent: Schema.NullOr(
          Schema.Struct({ executablePath: NullableString, createdAt: NullableNumber }),
        ),
      }),
    ),
  ),
);

const samePath = (left: string, right: string) =>
  left.replaceAll("/", "\\").toLowerCase() === right.replaceAll("/", "\\").toLowerCase();

/**
 * Whether the home's owner is a backend this desktop install launched and then lost: the same
 * executable running the same server entry, whose desktop is gone. Windows keeps a dead parent's
 * PID on the child, so a parent that started after the child is a reused PID, not the launcher.
 * A server someone started by hand, a service, or one whose desktop still runs is never ours.
 */
export function isOrphanedDesktopBackend(
  owner: WindowsOwnerProcess,
  install: { readonly executablePath: string; readonly backendEntryPath: string },
): boolean {
  if (owner.executablePath === null || owner.commandLine === null) return false;
  if (!samePath(owner.executablePath, install.executablePath)) return false;
  const commandLine = owner.commandLine.replaceAll("/", "\\").toLowerCase();
  if (!commandLine.includes(install.backendEntryPath.replaceAll("/", "\\").toLowerCase())) {
    return false;
  }
  const parent = owner.parent;
  if (parent === null) return true;
  return (
    parent.createdAt !== null && owner.createdAt !== null && parent.createdAt > owner.createdAt
  );
}

const QUERY = `
$c = Get-CimInstance Win32_Process -Filter "ProcessId=$env:ORTRES_OWNER_PID"
if ($null -eq $c) { 'null'; exit }
$p = Get-CimInstance Win32_Process -Filter "ProcessId=$($c.ParentProcessId)"
[pscustomobject]@{
  executablePath = $c.ExecutablePath
  commandLine = $c.CommandLine
  createdAt = if ($c.CreationDate) { $c.CreationDate.ToFileTimeUtc() } else { $null }
  parent = if ($null -eq $p) { $null } else { [pscustomobject]@{
    executablePath = $p.ExecutablePath
    createdAt = if ($p.CreationDate) { $p.CreationDate.ToFileTimeUtc() } else { $null }
  } }
} | ConvertTo-Json -Compress
`;

const readOwnerProcess = (pid: number) =>
  Effect.tryPromise({
    try: () =>
      exec(
        "powershell.exe",
        ["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", QUERY],
        {
          timeout: 10_000,
          windowsHide: true,
          env: { ...process.env, ORTRES_OWNER_PID: String(pid) },
        },
      ),
    catch: (cause) => new DesktopWindowsBackendRecoveryError({ operation: "inspect", cause }),
  }).pipe(
    Effect.flatMap(({ stdout }) =>
      decodeOwnerProcess(stdout.trim()).pipe(
        Effect.mapError(
          (cause) => new DesktopWindowsBackendRecoveryError({ operation: "inspect", cause }),
        ),
      ),
    ),
  );

/**
 * Stops the home's owner when it is a backend an earlier run of this desktop left behind, with
 * the processes it started. Returns whether it stopped one; anything else is left running.
 */
export const stopOrphanedDesktopBackend = Effect.fn(
  "DesktopWindowsBackendRecovery.stopOrphanedDesktopBackend",
)(function* (
  pid: number,
  install: { readonly executablePath: string; readonly backendEntryPath: string },
) {
  if (!Number.isInteger(pid) || pid <= 4 || pid === process.pid) return false;
  const owner = yield* readOwnerProcess(pid);
  if (owner === null || !isOrphanedDesktopBackend(owner, install)) return false;
  yield* Effect.tryPromise({
    try: () =>
      exec("taskkill.exe", ["/PID", String(pid), "/T", "/F"], {
        timeout: 10_000,
        windowsHide: true,
      }),
    catch: (cause) => new DesktopWindowsBackendRecoveryError({ operation: "stop", cause }),
  });
  return true;
});

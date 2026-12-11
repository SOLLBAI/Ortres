// @effect-diagnostics nodeBuiltinImport:off -- Desktop and CLI startup move the data folder before Electron or Effect exist.
// @effect-diagnostics globalConsole:off -- Startup runs before any Effect logger exists.
// @effect-diagnostics globalDate:off -- A staging suffix only needs uniqueness, not a Clock service.
import * as NodeFS from "node:fs";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";
import * as NodeSqlite from "node:sqlite";

const ORTRES_HOME_FOLDER = ".ortres";
const LEGACY_HOME_FOLDER = ".t3";
export const MOVED_MARKER_FILENAME = "MOVED_TO_ORTRES";

/** Directories whose `server-owner.sqlite` lock must be free before moving the home. */
const OWNERSHIP_STATE_DIRS = ["userdata", "dev"] as const;

/**
 * Whether a server holds the home's ownership lock (an exclusive transaction on
 * `server-owner.sqlite`). A read-only read is refused with SQLITE_BUSY only while it is held.
 */
export function homeOwnershipLockedAt(stateDir: string): boolean {
  try {
    const db = new NodeSqlite.DatabaseSync(NodePath.join(stateDir, "server-owner.sqlite"), {
      readOnly: true,
    });
    try {
      db.exec("PRAGMA busy_timeout = 0");
      db.prepare("SELECT count(*) FROM sqlite_master").get();
      return false;
    } finally {
      db.close();
    }
  } catch (cause) {
    // Anything but SQLITE_BUSY (a missing file included) leaves the decision to the backend.
    return cause instanceof Error && "errcode" in cause && cause.errcode === 5;
  }
}

type HomeMigrationResult =
  | { readonly status: "moved"; readonly from: string; readonly to: string }
  | { readonly status: "nothing-to-migrate"; readonly legacyDir: string; readonly newDir: string }
  | { readonly status: "already-migrated"; readonly legacyDir: string; readonly newDir: string }
  | {
      readonly status: "skipped-active-owner";
      readonly legacyDir: string;
      readonly newDir: string;
    }
  | {
      readonly status: "failed";
      readonly legacyDir: string;
      readonly newDir: string;
      readonly reason: string;
    };

interface HomeMigrationInput {
  readonly homeDirectory: string;
  readonly legacyFolder?: string;
  readonly newFolder?: string;
  /** Injected so tests can model a running server without opening SQLite. */
  readonly isStateDirOwned?: (stateDir: string) => boolean;
  readonly warn?: (message: string) => void;
}

const errorReason = (error: unknown): string =>
  error instanceof Error ? error.message : String(error);

const exists = (path: string): boolean => {
  try {
    return NodeFS.existsSync(path);
  } catch {
    return false;
  }
};

/**
 * Leaves something old tools can follow at the legacy path: a directory link when the platform
 * allows it, otherwise a small note. Either way, absolute paths recorded under the old home keep
 * resolving to the moved data.
 */
function leaveLegacyPointer(
  legacyDir: string,
  newDir: string,
  warn: (message: string) => void,
): void {
  try {
    // oxlint-disable-next-line t3code/no-global-process-runtime -- choosing the link kind is part of startup, not a testable runtime branch.
    NodeFS.symlinkSync(newDir, legacyDir, NodeOS.platform() === "win32" ? "junction" : "dir");
    return;
  } catch {
    // A junction needs no elevation, but shared folders can still refuse links; fall back to a note.
  }
  try {
    NodeFS.mkdirSync(legacyDir, { recursive: true });
    NodeFS.writeFileSync(
      NodePath.join(legacyDir, MOVED_MARKER_FILENAME),
      `Ortres now keeps its data in ${newDir}.\nThis note is left so older tools can find it.\n`,
    );
  } catch (error) {
    warn(`Could not leave a pointer at ${legacyDir}: ${errorReason(error)}`);
  }
}

function copyDirectory(from: string, to: string): void {
  NodeFS.cpSync(from, to, { recursive: true, preserveTimestamps: true, verbatimSymlinks: true });
}

/**
 * Moves `~/.t3` to `~/.ortres` once. Same-drive moves are a rename; across drives the data is
 * copied to a staging folder, swapped into place, and only then is the old folder removed, so a
 * failure never leaves half a home. A home a server still owns is left untouched.
 */
export function migrateLegacyHome(input: HomeMigrationInput): HomeMigrationResult {
  const legacyDir = NodePath.join(input.homeDirectory, input.legacyFolder ?? LEGACY_HOME_FOLDER);
  const newDir = NodePath.join(input.homeDirectory, input.newFolder ?? ORTRES_HOME_FOLDER);
  const warn = input.warn ?? ((message: string) => console.warn(message));
  const isOwned = input.isStateDirOwned ?? homeOwnershipLockedAt;

  if (exists(newDir)) return { status: "already-migrated", legacyDir, newDir };
  if (!exists(legacyDir)) return { status: "nothing-to-migrate", legacyDir, newDir };
  // A symlink here is a pointer the previous migration already left; it still carries the data.
  try {
    if (NodeFS.lstatSync(legacyDir).isSymbolicLink()) {
      return { status: "already-migrated", legacyDir, newDir };
    }
  } catch {
    // Fall through: treating an unreadable folder as absent would be worse than reporting a failure.
  }
  if (OWNERSHIP_STATE_DIRS.some((dir) => isOwned(NodePath.join(legacyDir, dir)))) {
    return { status: "skipped-active-owner", legacyDir, newDir };
  }

  const staging = `${newDir}.migrating-${process.pid}-${Date.now()}`;
  try {
    try {
      NodeFS.renameSync(legacyDir, newDir);
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code !== "EXDEV") throw error;
      // Cross-drive: finish the copy before touching the original.
      copyDirectory(legacyDir, staging);
      const backup = `${legacyDir}.moved-${Date.now()}`;
      NodeFS.renameSync(legacyDir, backup);
      try {
        NodeFS.renameSync(staging, newDir);
      } catch (swapError) {
        NodeFS.renameSync(backup, legacyDir);
        throw swapError;
      }
      try {
        NodeFS.rmSync(backup, { recursive: true, force: true });
      } catch (cleanupError) {
        warn(`Moved the home but could not remove ${backup}: ${errorReason(cleanupError)}`);
      }
    }
    leaveLegacyPointer(legacyDir, newDir, warn);
    return { status: "moved", from: legacyDir, to: newDir };
  } catch (error) {
    try {
      if (exists(staging)) NodeFS.rmSync(staging, { recursive: true, force: true });
    } catch {
      // Best effort: a leftover staging folder is reported below through the original failure.
    }
    if (exists(newDir) && !exists(legacyDir)) {
      leaveLegacyPointer(legacyDir, newDir, warn);
      return { status: "moved", from: legacyDir, to: newDir };
    }
    return { status: "failed", legacyDir, newDir, reason: errorReason(error) };
  }
}

/**
 * Runs the folder move for a process that is starting. Returns whether the rest of startup should
 * keep using the legacy folder (a server owns it, or the move failed) and a line to log.
 */
export function migrateLegacyHomeAtStartup(input: {
  readonly homeDirectory: string;
  readonly isStateDirOwned?: (stateDir: string) => boolean;
  readonly warn?: (message: string) => void;
}): { readonly keepLegacyHome: boolean; readonly message: string | null } {
  const result = migrateLegacyHome(input);
  switch (result.status) {
    case "moved":
      return { keepLegacyHome: false, message: `Moved ${result.from} to ${result.to}.` };
    case "skipped-active-owner":
      return {
        keepLegacyHome: true,
        message: `${result.legacyDir} is in use by a running server; keeping it as the data folder.`,
      };
    case "failed":
      return {
        keepLegacyHome: true,
        message: `Could not move ${result.legacyDir} to ${result.newDir} (${result.reason}); keeping ${result.legacyDir}.`,
      };
    case "already-migrated":
    case "nothing-to-migrate":
      return { keepLegacyHome: false, message: null };
  }
}

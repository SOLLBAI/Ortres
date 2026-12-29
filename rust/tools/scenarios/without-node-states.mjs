/** What each flow of `run.mjs` does against `ortresd --without-node`, one line per flow. */
const runs = { state: "runs" };
/** It has to fail with an error that `how` matches, so that a line out of date turns the run red. */
const fails = (why, how) => ({ state: "expected to fail", why, how });
const notApplicable = (why) => ({ state: "not applicable", why });

const JAVASCRIPT_BODIES =
  "workflow definitions and bodies are JavaScript, which only the Node server runs";
const NO_DRIVER = /its SDK is JavaScript|No orchestration provider adapter is registered/i;

export const WITHOUT_NODE_STATES = {
  smoke: runs,
  "smoke-old-database": runs,
  "open-project-dispatch-turn": runs,
  "approval-and-diff": runs,
  "switch-branch": runs,
  "terminal-command": runs,
  "preview-tabs": runs,
  "server-reads": runs,
  "server-config": runs,
  "linked-environments": runs,
  "change-settings": runs,
  "refresh-providers": runs,
  "model-servers": runs,
  "check-secret": runs,
  "usage-limit-source": runs,
  "provider-sign-in": runs,
  "relay-and-sign-in": runs,
  "pull-request-refreshes": runs,
  "codex-turns": runs,
  "codex-limit": runs,
  "claude-turns": runs,
  "claude-asks": runs,
  "claude-tasks": runs,
  "claude-workflow": runs,
  "claude-limits": runs,
  "opencode-turns": runs,
  "opencode2-turns": runs,
  "kiro-turns": runs,
  "grok-turns": runs,
  "fx-turns": runs,
  "pi-turns": runs,
  "omp-turns": runs,
  "muse-turns": fails("Muse runs in a JavaScript SDK in the Node server's worker", NO_DRIVER),
  "cursor-turns": fails("Cursor runs in a JavaScript SDK in the Node server's worker", NO_DRIVER),
  "opencode-model-server": runs,
  "opencode2-model-server": runs,
  "provider-updates": runs,
  "antigravity-turns": runs,
  "noname-turns": runs,
  "acp-session-import": runs,
  "acp-session-import-turn": runs,
  "project-doors": runs,
  "mcp-tools": runs,
  "mcp-endpoint": runs,
  "mcp-protocol": runs,
  "mcp-schedule-tools": runs,
  "mcp-thread-tools": runs,
  "mcp-team-tools": runs,
  "mcp-environment-tools": runs,
  "mcp-workflow-tools": fails(JAVASCRIPT_BODIES, /the workflow definition to load/),
  "mcp-preview-tools": fails(
    "the browser of the server runs in Node",
    /Every preview tool says: Browser tabs on the server need Node/,
  ),
  "codex-output": runs,
  "codex-suggestions": runs,
  "thread-branch-sync": runs,
  "auth-pairing": runs,
  "auth-revocation": runs,
  "auth-dpop": runs,
  "auth-server": runs,
  "auth-crash": runs,
  "auth-mtls": runs,
  "link-threads": runs,
  "connect-link": runs,
  "socket-e2ee": runs,
  "scheduled-tasks": runs,
  "service-update": notApplicable("the launcher of the service starts t3, which is Node"),
  "desktop-update": notApplicable("the desktop app starts ortresd beside a Node server"),
  "thread-attachments": runs,
  "thread-forwarded": runs,
  "history-import": runs,
  "mcp-html-tools": runs,
  "preview-profiles": runs,
  "host-token-in-1password": runs,
  "thread-queue": runs,
  "thread-steer": runs,
  "thread-stop": runs,
  "thread-approval": runs,
  "thread-rollback": runs,
  "thread-fork": runs,
  "thread-archive": runs,
  "thread-delete": runs,
  "thread-restart": runs,
  "thread-methods": runs,
  "thread-launch": runs,
  "thread-owners": runs,
  "settings-owners": runs,
  "workflow-flow": fails(JAVASCRIPT_BODIES, /the workflow definition to load/),
  "workflow-definitions": fails(JAVASCRIPT_BODIES, /workflows\.|definition/),
  "tasks-and-team": runs,
  "command-project": runs,
  "command-thread": runs,
  "command-theme": runs,
  "command-status": runs,
  "command-pair": runs,
  "command-environment": runs,
  "command-install": runs,
  "start-moves-old-home": runs,
};

/** The flows without a line and the lines without a flow, each in words. */
export function gaps(names) {
  const known = Object.keys(WITHOUT_NODE_STATES);
  return [
    ...names
      .filter((name) => !known.includes(name))
      .map((name) => `${name} has no line in without-node-states.mjs`),
    ...known
      .filter((name) => !names.includes(name))
      .map((name) => `without-node-states.mjs has a line for ${name}, which is no flow`),
  ];
}

/**
 * What a result means. `problems` are the words of what went wrong, from the server or from the
 * comparison with Node; none means that it passed.
 */
export function judge({ state, how, why } = runs, problems) {
  if (state !== "expected to fail") {
    return problems.length === 0 ? { ok: true, says: "PASS" } : { ok: false, says: "FAIL" };
  }
  if (problems.length === 0) {
    return { ok: false, says: `PASS, but it is expected to fail (${why}): change its line` };
  }
  return problems.some((problem) => how.test(problem))
    ? { ok: true, says: `EXPECTED FAILURE (${why})` }
    : { ok: false, says: `FAIL, and not as expected (${why})` };
}

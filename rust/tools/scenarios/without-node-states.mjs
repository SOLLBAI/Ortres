/** What each flow of `run.mjs` does against `ortresd --without-node`, one line per flow. */
const runs = { state: "runs" };
/** It has to fail with an error that `how` matches, so that a line out of date turns the run red. */
const fails = (why, how) => ({ state: "expected to fail", why, how });
const notApplicable = (why) => ({ state: "not applicable", why });

const JAVASCRIPT_BODIES =
  "workflow definitions and bodies are JavaScript, which only the Node server runs";
const NO_DRIVER = /not registered in this build/i;
const NO_ACP_AGENT =
  /'acpRegistry' is not registered|agents of the ACP registry|provider instance is unavailable/i;
/** `Replay (dev)` and the agents of the MCP flows are such agents. */
const noAcpAgent = fails("agents of the ACP registry do not start without Node yet", NO_ACP_AGENT);

export const WITHOUT_NODE_STATES = {
  smoke: runs,
  "smoke-old-database": runs,
  "open-project-dispatch-turn": noAcpAgent,
  "approval-and-diff": noAcpAgent,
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
  "antigravity-turns": fails(
    "Antigravity does not run without Node yet",
    /cannot run Antigravity without Node/,
  ),
  "acp-session-import": noAcpAgent,
  "project-doors": runs,
  "mcp-tools": noAcpAgent,
  "mcp-endpoint": noAcpAgent,
  "mcp-protocol": noAcpAgent,
  "mcp-schedule-tools": noAcpAgent,
  "mcp-thread-tools": noAcpAgent,
  "mcp-team-tools": noAcpAgent,
  "mcp-environment-tools": noAcpAgent,
  // Its caller is such an agent. Once that one starts, the workflows fail.
  "mcp-workflow-tools": noAcpAgent,
  "mcp-preview-tools": noAcpAgent,
  "codex-output": runs,
  "codex-suggestions": runs,
  "thread-branch-sync": noAcpAgent,
  "auth-pairing": runs,
  "auth-revocation": runs,
  "auth-dpop": runs,
  "auth-server": runs,
  "auth-crash": runs,
  "auth-mtls": fails("--without-node refuses --mtls", /--without-node does not know --mtls/),
  "link-threads": runs,
  "connect-link": runs,
  "socket-e2ee": runs,
  "scheduled-tasks": noAcpAgent,
  "service-update": notApplicable("the launcher of the service starts t3, which is Node"),
  "desktop-update": notApplicable("the desktop app starts ortresd beside a Node server"),
  "thread-attachments": noAcpAgent,
  "thread-forwarded": noAcpAgent,
  "history-import": runs,
  "mcp-html-tools": noAcpAgent,
  "preview-profiles": runs,
  "host-token-in-1password": runs,
  "thread-queue": noAcpAgent,
  "thread-steer": noAcpAgent,
  "thread-stop": noAcpAgent,
  "thread-approval": noAcpAgent,
  "thread-rollback": noAcpAgent,
  "thread-fork": noAcpAgent,
  "thread-archive": noAcpAgent,
  "thread-delete": noAcpAgent,
  "thread-restart": noAcpAgent,
  "thread-methods": noAcpAgent,
  "thread-launch": noAcpAgent,
  "thread-owners": noAcpAgent,
  "workflow-flow": fails(JAVASCRIPT_BODIES, /the workflow definition to load/),
  "workflow-definitions": fails(JAVASCRIPT_BODIES, /workflows\.|definition/),
  "tasks-and-team": runs,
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

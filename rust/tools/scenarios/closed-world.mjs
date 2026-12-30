/**
 * Shuts this process, and all that it starts, off from the accounts and the network of whoever runs
 * it. `gh` finds its sign-in in the key store of the system, and Node's `fetch` takes no proxy, so
 * neither an empty configuration nor a dead proxy is enough.
 */
import * as NodeFS from "node:fs";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";

import "./only-loopback.mjs";

const WINDOWS = NodePath.sep === "\\";
const PRELOAD = `--import=${new URL("./only-loopback.mjs", import.meta.url).href}`;
const CLOSED_PROXY = "http://127.0.0.1:9";
const LOOPBACK = "localhost,127.0.0.1,::1";

/** Programs that can be signed in to a forge. They are always made up. */
const FORGE_PROGRAMS = ["gh", "glab", "az", "cafe", "src", "origin", "tea", "fj"];
/** Programs with accounts of their own. They are made up where one is installed. */
const OTHER_PROGRAMS = (
  "codex claude agent cursor-agent grok opencode kilo agy kiro-cli " +
  "pi muse fx gemini copilot op bw tailscale cloudflared"
).split(" ");
const SECRET_VARIABLES = new RegExp(
  [
    "TOKEN|SECRET|PASSW|CREDENTIAL|API_?KEY|ACCESS_?KEY|PRIVATE_?KEY|ASKPASS",
    "^SSH_|^XDG_|^ZDOTDIR$|^GIT_",
    "^(?:GH|GITHUB|GITLAB|GLAB|BITBUCKET|FORGEJO|GITEA|TEA|FJ|SRC|CAFE|LINEAR|JIRA|VIKUNJA)_",
    "^(?:CLAUDE|CODEX|ANTHROPIC|OPENAI|CURSOR|XAI|GEMINI|AWS|GOOGLE|AZURE|GCM|OP)_",
    "^(?:ORTRES|T3CODE|T3|VITE)_",
  ].join("|"),
  "i",
);
/** A test that has a browser of its own names it here. */
const KEPT = new Set(["ORTRES_TEST_HEADLESS_SHELL"]);

let world;

const pathKeyOf = (env) => Object.keys(env).find((key) => key.toUpperCase() === "PATH") ?? "PATH";

const isInstalled = (name, path) =>
  path
    .split(NodePath.delimiter)
    .filter(Boolean)
    .some((folder) =>
      (WINDOWS ? [".exe", ".cmd", ".bat", ".com"] : [""]).some((ending) =>
        NodeFS.existsSync(NodePath.join(folder, `${name}${ending}`)),
      ),
    );

/**
 * On Windows a program that starts another by its bare name finds only an `.exe`, and the server
 * reads PATH from the registry again. `where.exe` fails for whatever it is asked, and reaches
 * nothing.
 */
function writeProgram(folder, name) {
  if (WINDOWS) {
    const where = NodePath.join(process.env.SystemRoot ?? "C:\\Windows", "System32", "where.exe");
    NodeFS.copyFileSync(where, NodePath.join(folder, `${name}.exe`));
    return;
  }
  const text = `#!/bin/sh
case "$1" in --version|version) echo "${name} version 0.0.0"; exit 0 ;; esac
echo "You are not signed in: this ${name} is made up." >&2
exit 1
`;
  NodeFS.writeFileSync(NodePath.join(folder, name), text, { mode: 0o755 });
}

/** The server asks a login shell for PATH, whose folders then come before its own. */
function writeProfiles(home, path) {
  if (WINDOWS) return;
  const text = `export PATH='${path.replaceAll("'", "'\\''")}':"$PATH"\n`;
  NodeFS.mkdirSync(home, { recursive: true });
  for (const name of [".profile", ".zprofile", ".zshrc"]) {
    const file = NodePath.join(home, name);
    if (!NodeFS.existsSync(file)) NodeFS.writeFileSync(file, text);
  }
}

/**
 * Changes the environment of this process, once. `folder` is a temporary one to keep what this
 * needs, `user` the home in it, and `identity` lets Git commit without a name of its own.
 */
export function closeWorld({ folder, user, identity = false } = {}) {
  if (world !== undefined) return world;
  const root =
    folder ??
    NodeFS.realpathSync.native(
      NodeFS.mkdtempSync(NodePath.join(NodeOS.tmpdir(), "ortres-closed-world-")),
    );
  const home = user ?? NodePath.join(root, "user");
  const programs = NodePath.join(root, "made-up-programs");
  const [roaming, local] = ["Roaming", "Local"].map((name) => NodePath.join(home, "AppData", name));
  for (const path of [programs, roaming, local]) NodeFS.mkdirSync(path, { recursive: true });

  const { env } = process;
  for (const name of Object.keys(env)) {
    if (SECRET_VARIABLES.test(name) && !KEPT.has(name)) delete env[name];
  }
  const pathKey = pathKeyOf(env);
  const path = env[pathKey] ?? "";
  for (const name of FORGE_PROGRAMS) writeProgram(programs, name);
  for (const name of OTHER_PROGRAMS) if (isInstalled(name, path)) writeProgram(programs, name);
  env[pathKey] = withPrograms(path, programs, []);

  const gitConfig = NodePath.join(root, "gitconfig");
  const author = "[user]\n\tname = Scenario\n\temail = scenario@example.invalid\n";
  NodeFS.writeFileSync(gitConfig, `[credential]\n\thelper =\n${identity ? author : ""}`);
  const refused = NodePath.join(root, "refused.ndjson");
  NodeFS.writeFileSync(refused, "");
  Object.assign(env, {
    HOME: home,
    USERPROFILE: home,
    APPDATA: roaming,
    LOCALAPPDATA: local,
    XDG_CONFIG_HOME: NodePath.join(home, ".config"),
    HTTP_PROXY: CLOSED_PROXY,
    HTTPS_PROXY: CLOSED_PROXY,
    ALL_PROXY: CLOSED_PROXY,
    http_proxy: CLOSED_PROXY,
    https_proxy: CLOSED_PROXY,
    all_proxy: CLOSED_PROXY,
    NO_PROXY: LOOPBACK,
    no_proxy: LOOPBACK,
    GH_CONFIG_DIR: NodePath.join(root, "gh"),
    GLAB_CONFIG_DIR: NodePath.join(root, "glab"),
    AZURE_CONFIG_DIR: NodePath.join(root, "azure"),
    AZURE_CORE_COLLECT_TELEMETRY: "0",
    GIT_CONFIG_GLOBAL: gitConfig,
    GIT_ALLOW_PROTOCOL: "file",
    GIT_TERMINAL_PROMPT: "0",
    // A server looks up the newest version of its agents with `npm view`, and npm its own.
    npm_config_offline: "true",
    npm_config_update_notifier: "false",
    SCENARIO_REFUSED: refused,
  });
  delete env.HOMEDRIVE;
  delete env.HOMEPATH;
  env.NODE_OPTIONS = withPreload(env.NODE_OPTIONS);
  if (!NodeOS.homedir().startsWith(root)) throw new Error("The home is still a real one");
  writeProfiles(home, env[pathKey]);

  world = { root, programs, refused, reported: 0 };
  process.on("exit", (code) => {
    const left = takeRefused();
    if (left.length > 0) {
      console.error(`This run asked for a host that is not this machine: ${left.join(", ")}`);
      if (code === 0) process.exitCode = 1;
    }
    if (folder === undefined) NodeFS.rmSync(root, { recursive: true, force: true });
  });
  return world;
}

function withPreload(options = "") {
  return options.includes(PRELOAD) ? options : `${PRELOAD} ${options}`.trim();
}

/** Before the first folder that is not of this run, so that what a flow makes up itself wins. */
function withPrograms(path, programs, own) {
  const folders = path.split(NodePath.delimiter).filter(Boolean);
  if (folders.includes(programs)) return path;
  const made = [NodeFS.realpathSync.native(NodeOS.tmpdir()), NodeOS.tmpdir(), ...own].map(
    (folder) => NodePath.resolve(folder).toLowerCase(),
  );
  const isMade = (folder) =>
    made.some((one) =>
      `${NodePath.resolve(folder).toLowerCase()}${NodePath.sep}`.startsWith(
        `${one}${NodePath.sep}`,
      ),
    );
  const at = folders.findIndex((folder) => !isMade(folder));
  folders.splice(at === -1 ? folders.length : at, 0, programs);
  return folders.join(NodePath.delimiter);
}

/**
 * `env` for a server, whatever a flow put in place of what `closeWorld` set. `own` are folders of
 * this run outside the temporary one.
 */
export function keepClosed(env, { throughProxy = false, own = [] } = {}) {
  closeWorld();
  const pathKey = pathKeyOf(env);
  const closed = {
    ...env,
    [pathKey]: withPrograms(env[pathKey] ?? "", world.programs, own),
    NODE_OPTIONS: withPreload(env.NODE_OPTIONS),
    SCENARIO_REFUSED: world.refused,
    // ortresd takes the proxy only where Node was told to.
    ...(throughProxy ? { NODE_USE_ENV_PROXY: "1" } : {}),
  };
  const home = closed.HOME ?? "";
  if (!NodePath.isAbsolute(home) || home === NodeOS.userInfo().homedir) {
    throw new Error("A server needs a home of its own");
  }
  writeProfiles(home, closed[pathKey]);
  return closed;
}

/** The hosts that were refused since the last call, each with its port. */
export function takeRefused() {
  if (world === undefined) return [];
  const lines = NodeFS.existsSync(world.refused)
    ? NodeFS.readFileSync(world.refused, "utf8").split("\n").filter(Boolean)
    : [];
  const fresh = lines.slice(world.reported).map((line) => JSON.parse(line));
  world.reported = lines.length;
  return [...new Set(fresh.map(({ host, port }) => `${host}:${port}`))];
}

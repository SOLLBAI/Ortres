/** Runs `t3` commands as a user of a made-up home does, with the program of the backend. */
import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";

import { keepClosed } from "./closed-world.mjs";
import { killTree, offlineEnv, sanitizedEnv } from "./harness.mjs";
import { nodeBin } from "./node-reference.mjs";

const COMMAND_LIMIT_MS = 90_000;

const isWithin = (folder, path) => {
  const relative = NodePath.relative(folder, path);
  return relative !== "" && !relative.startsWith("..") && !NodePath.isAbsolute(relative);
};

/** The variables of a user whose home, and all that is looked up from it, is in `tmp`. */
export function madeUpUser(tmp) {
  const user = NodePath.join(tmp, "user");
  const local = NodePath.join(user, "AppData", "Local");
  const roaming = NodePath.join(user, "AppData", "Roaming");
  for (const folder of [local, roaming]) NodeFS.mkdirSync(folder, { recursive: true });
  const env = {
    HOME: user,
    USERPROFILE: user,
    LOCALAPPDATA: local,
    APPDATA: roaming,
    XDG_CONFIG_HOME: NodePath.join(user, ".config"),
    XDG_DATA_HOME: NodePath.join(user, ".local", "share"),
  };
  return { user, env };
}

/** Throws unless a program that gets `env` finds its home in `tmp`, a temporary folder. */
export function requireMadeUpHome(env, tmp) {
  const temporary = NodeFS.realpathSync.native(NodeOS.tmpdir());
  const { status, stdout } = NodeChildProcess.spawnSync(
    process.execPath,
    ["-p", "JSON.stringify([os.homedir(), process.env.HOME, process.env.USERPROFILE])"],
    { env, encoding: "utf8", timeout: 30_000, windowsHide: true },
  );
  const homes = status === 0 ? JSON.parse(stdout) : [];
  const isMadeUp = (home) =>
    typeof home === "string" && isWithin(tmp, home) && home !== NodeOS.homedir();
  const named = Object.keys(env).filter((name) => /^(ORTRES|T3CODE|T3)_.*HOME$/i.test(name));
  if (isWithin(temporary, tmp) && homes.length === 3 && homes.every(isMadeUp) && !named.length) {
    return;
  }
  throw new Error(`Nothing runs here: the home is not a made-up one (${homes.join(", ")})`);
}

/** The program and first arguments that are `t3` on this backend. */
export function programOf({ backend, child }, repoRoot) {
  return backend === "without-node"
    ? [child.spawnfile, "--without-node"]
    : [process.execPath, nodeBin];
}

/** What a command that failed says: Node may log it with a stack, else it is in a frame. */
function messageOf({ stdout, stderr }) {
  const logged = /^\[[\d:.]+\] ERROR \(#\d+\): \w+: ([\s\S]*?)\n\s+at /mu.exec(stdout);
  return (logged?.[1] ?? /ERRORS?\n {2}([\s\S]*)$/u.exec(stderr)?.[1] ?? stderr).trim();
}

/**
 * `t3 ...` for one server. `home: false` names no home, which is then the made-up user's own.
 * The answer has `message` in place of the two outputs where the command failed.
 */
export function commandsOf(server, repoRoot, { home = server.home } = {}) {
  const { user, env: homes } = madeUpUser(server.tmp);
  const env = keepClosed(sanitizedEnv({ ...offlineEnv(server.tmp), ...homes, NO_COLOR: "1" }), {
    throughProxy: server.backend !== "node",
  });
  requireMadeUpHome(env, server.tmp);
  const [program, ...first] = programOf(server, repoRoot);

  const run = async (args, { cwd = user, input = "", extra = {}, named = home } = {}) => {
    const location = named === false ? [] : ["--base-dir", named];
    const child = NodeChildProcess.spawn(program, [...first, ...args, ...location], {
      cwd,
      env: { ...env, ...extra },
      stdio: ["pipe", "pipe", "pipe"],
      windowsHide: true,
      detached: NodePath.sep !== "\\",
    });
    const texts = { stdout: "", stderr: "" };
    child.stdout.setEncoding("utf8").on("data", (text) => (texts.stdout += text));
    child.stderr.setEncoding("utf8").on("data", (text) => (texts.stderr += text));
    child.stdin.on("error", () => {});
    child.stdin.end(input);
    const limit = setTimeout(() => killTree(child), COMMAND_LIMIT_MS);
    const code = await new Promise((resolve, reject) => {
      child.once("error", reject);
      child.once("close", resolve);
    }).finally(() => clearTimeout(limit));
    // Without Node a hint names this program with its option, where Node's says `t3`.
    const own = [`${program} --without-node`, `"${program}" --without-node`];
    const plain = (text) =>
      own.reduce(
        (said, command) => said.replaceAll(command, "t3"),
        text.replaceAll("\r\n", "\n").replace(/^ {2}--(?:wizard|completions) .*\n/gmu, ""),
      );
    return { code, stdout: plain(texts.stdout), stderr: plain(texts.stderr) };
  };

  /** Fails unless the command ends with `code`. */
  const expectCode = async (code, args, options) => {
    const answer = await run(args, options);
    if (answer.code === code) return answer;
    const said = `${answer.stdout}\n${answer.stderr}`.slice(-3000);
    throw new Error(`t3 ${args.join(" ")} ended with ${answer.code} instead of ${code}\n${said}`);
  };

  return {
    user,
    env,
    program: [program, ...first],
    /** What a command that succeeds prints. */
    ok: async (args, options) => (await expectCode(0, args, options)).stdout,
    json: async (args, options) => JSON.parse((await expectCode(0, args, options)).stdout),
    /** What a command that fails says. */
    refused: async (args, options) => messageOf(await expectCode(1, args, options)),
    ended: expectCode,
  };
}

/**
 * Proves that no Node server runs behind `ortresd --without-node`. Agents may be Node programs, as
 * the scenario's own are; what counts is a Node process that runs the server's code.
 */
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

const IS_NODE = /^(?:"[^"]*[\\/]node(?:\.exe)?"|(?:\S*[\\/])?node(?:\.exe)?)(?=[\s:]|$)/i;
/** `scripts` holds the replay agent. */
const SERVER_CODE =
  /(?:^|[\\/\s"'])(?:apps[\\/]server|node_modules[\\/](?:ortres|t3))[\\/](?!scripts[\\/])/i;

const startsOf = (tmp) => NodePath.join(tmp, "node-starts.ndjson");

/** The variables that make every Node program under a server note itself. */
export function witnessNode(tmp, { NODE_OPTIONS = "" }) {
  const hook = new URL("./note-node.mjs", import.meta.url).href;
  return {
    // First, as another hook may never return.
    NODE_OPTIONS: `--import=${hook} ${NODE_OPTIONS}`.trim(),
    SCENARIO_NODE_STARTS: startsOf(tmp),
  };
}

/** Whether a command line, as `ps` or Windows gives it, is a Node server or a worker of one. */
export const isNodeServer = (name) => IS_NODE.test(name) && SERVER_CODE.test(name);

/** What ran or runs the server's code: of `running`, and of all that noted itself in `tmp`. */
export function nodeServers(tmp, running) {
  const file = startsOf(tmp);
  const noted = NodeFS.existsSync(file)
    ? NodeFS.readFileSync(file, "utf8")
        .split("\n")
        .filter(Boolean)
        .map((line) => JSON.parse(line))
        .filter(({ args }) => SERVER_CODE.test(args[0] ?? ""))
        .map(({ pid, args }) => [pid, `node ${args.join(" ")}`])
    : [];
  const seen = running.filter(({ name }) => isNodeServer(name)).map(({ pid, name }) => [pid, name]);
  return [...new Map([...seen, ...noted])].map(([pid, line]) => `${pid}: ${line}`.slice(0, 300));
}

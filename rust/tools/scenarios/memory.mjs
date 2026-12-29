/**
 * The memory of Ortres itself in a run: the server and what it started, without the agents. Windows
 * counts private bytes, Linux the pages of a process that no other one shares, and macOS, where
 * only the resident size is to be had, that.
 */
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

const MEBIBYTE = 1024 * 1024;

const slashes = (text) => text.replaceAll("\\", "/");

function linuxPrivateBytes(pid) {
  let kibibytes = 0;
  try {
    const rollup = NodeFS.readFileSync(`/proc/${pid}/smaps_rollup`, "utf8");
    for (const [, size] of rollup.matchAll(/^(?:Private_\w+|Swap):\s+(\d+) kB$/gm)) {
      kibibytes += Number(size);
    }
  } catch (error) {
    // It ended meanwhile.
    if (error.code !== "ENOENT" && error.code !== "ESRCH") throw error;
  }
  return kibibytes * 1024;
}

function bytesOf({ pid, memory }) {
  if (NodePath.sep === "\\") return memory;
  return NodeFS.existsSync("/proc/self/smaps_rollup") ? linuxPrivateBytes(pid) : memory * 1024;
}

/** `processes` without the agents and all that those started. `tmp` holds the agents' programs. */
export function withoutAgents({ root, processes }, tmp) {
  const isAgent = ({ pid, name }) => {
    const line = slashes(name);
    return (
      pid !== root &&
      (/\/rust\/tools\/scenarios\/|\/dev-replay-agent\.ts/.test(line) ||
        ["codex", "claude", "agent"].some((folder) => line.includes(`${slashes(tmp)}/${folder}/`)))
    );
  };
  const agents = new Set(processes.filter(isAgent).map(({ pid }) => pid));
  for (let size = -1; size !== agents.size;) {
    size = agents.size;
    for (const { pid, parent } of processes) if (agents.has(parent)) agents.add(pid);
  }
  return processes.filter(({ pid }) => !agents.has(pid));
}

/** What the server of `backend` holds now, in MiB. */
export function measure(backend) {
  const measured = backend.memory();
  const toMebibytes = (bytes) => Math.round((bytes / MEBIBYTE) * 10) / 10;
  const parts = withoutAgents(measured, backend.tmp).map((one) => {
    // Windows gives the name of the program before its command line.
    const [, program] = /^(?:\S*\/)?([^\s/:]+)/.exec(one.name) ?? [];
    return { program, isServer: one.pid === measured.root, bytes: bytesOf(one) };
  });
  const sum = (some) => toMebibytes(some.reduce((total, { bytes }) => total + bytes, 0));
  return {
    total: sum(parts),
    server: sum(parts.filter(({ isServer }) => isServer)),
    others: parts
      .filter(({ isServer }) => !isServer)
      .map(({ program, bytes }) => ({ program, mebibytes: toMebibytes(bytes) })),
  };
}

export const describeMemory = ({ total, server, others }) =>
  `${total} MiB (${[
    `the server ${server}`,
    ...others.map(({ program, mebibytes }) => `${program} ${mebibytes}`),
  ].join(", ")})`;

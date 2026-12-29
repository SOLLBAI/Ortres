/**
 * The memory of Ortres itself in a run: the server and what it started, without the agents. Windows
 * counts private bytes, Linux the pages of a process that no other one shares, and macOS, where
 * only the resident size is to be had, that. On Linux those pages include the program's own code as
 * far as it was read, which the split by `splitOf` shows apart.
 */
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

const MEBIBYTE = 1024 * 1024;
const toMebibytes = (bytes) => Math.round((bytes / MEBIBYTE) * 10) / 10;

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

const LABELS = {
  RssAnon: "anonymous",
  RssFile: "of files",
  RssShmem: "shared memory",
  VmSwap: "swapped",
  Pss: "proportional",
};

/** kB of each field that `names` matches. */
const kibibytesIn = (text, names) =>
  [...text.matchAll(/^(\w+):\s+(\d+) kB$/gm)]
    .filter(([, name]) => names.includes(name))
    .map(([, name, size]) => [name, Number(size)]);

/** Resident kB of a `smaps`, by what is mapped. `written` are the pages of a file copied on write. */
export function mappingsOf(smaps, program) {
  const groups = {};
  let group;
  for (const line of smaps.split("\n")) {
    const [, path] = /^[0-9a-f]+-[0-9a-f]+ \S+ \S+ \S+ \d+\s*(.*)$/.exec(line) ?? [];
    if (path !== undefined) {
      const kind =
        path === program
          ? "the program"
          : path.startsWith("/")
            ? "other files"
            : path === "[heap]" || path === "[stack]"
              ? path.slice(1, -1)
              : "other anonymous";
      group = groups[kind] ??= { resident: 0, written: 0 };
      continue;
    }
    const [, name, size] = /^(Rss|Anonymous):\s+(\d+) kB$/.exec(line) ?? [];
    if (name === "Rss") group.resident += Number(size);
    if (name === "Anonymous") group.written += Number(size);
  }
  return groups;
}

/** What the memory of one process consists of, in kB. A debug build maps hundreds of MB of code. */
function splitOf({ pid, memory, resident }) {
  if (NodePath.sep === "\\") {
    return { sizes: { "private bytes": memory / 1024, "working set": resident / 1024 } };
  }
  if (!NodeFS.existsSync("/proc/self/smaps_rollup")) return { sizes: { resident } };
  try {
    const read = (file) => NodeFS.readFileSync(`/proc/${pid}/${file}`, "utf8");
    const status = read("status");
    const sizes = [
      ...kibibytesIn(status, ["RssAnon", "RssFile", "RssShmem", "VmSwap"]),
      ...kibibytesIn(read("smaps_rollup"), ["Pss"]),
    ].map(([name, size]) => [LABELS[name], size]);
    return {
      sizes: Object.fromEntries(sizes),
      threads: Number(/^Threads:\s+(\d+)$/m.exec(status)?.[1]),
      mappings: mappingsOf(read("smaps"), NodeFS.readlinkSync(`/proc/${pid}/exe`)),
    };
  } catch (error) {
    if (error.code !== "ENOENT" && error.code !== "ESRCH") throw error;
    return { sizes: {} };
  }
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
  const parts = withoutAgents(measured, backend.tmp).map((one) => {
    // Windows gives the name of the program before its command line.
    const [, program] = /^(?:\S*\/)?([^\s/:]+)/.exec(one.name) ?? [];
    const isServer = one.pid === measured.root;
    const split = isServer || program?.startsWith("ortresd") ? splitOf(one) : undefined;
    return { program, isServer, bytes: bytesOf(one), split };
  });
  const sum = (some) => toMebibytes(some.reduce((total, { bytes }) => total + bytes, 0));
  return {
    total: sum(parts),
    server: sum(parts.filter(({ isServer }) => isServer)),
    others: parts
      .filter(({ isServer }) => !isServer)
      .map(({ program, bytes }) => ({ program, mebibytes: toMebibytes(bytes) })),
    splits: parts
      .filter(({ split }) => split !== undefined)
      .map(({ program, isServer, split }) => ({
        process: isServer ? "the server" : program,
        ...split,
      })),
  };
}

const fromKibibytes = (size) => toMebibytes(size * 1024);

/** One line for each process of Ortres itself. */
export const describeSplits = ({ splits }) =>
  splits.map(({ process, sizes, threads, mappings = {} }) => {
    const words = Object.entries(sizes).map(([name, size]) => `${name} ${fromKibibytes(size)}`);
    const mapped = Object.entries(mappings).map(
      ([name, { resident, written }]) =>
        `${name} ${fromKibibytes(resident)}` +
        (name === "the program" ? ` (${fromKibibytes(written)} written)` : ""),
    );
    return [
      `${process}: ${words.join(", ")}`,
      ...(mapped.length > 0 ? [`mapped: ${mapped.join(", ")}`] : []),
      ...(threads === undefined ? [] : [`${threads} threads`]),
    ].join("; ");
  });

export const describeMemory = ({ total, server, others }) =>
  `${total} MiB (${[
    `the server ${server}`,
    ...others.map(({ program, mebibytes }) => `${program} ${mebibytes}`),
  ].join(", ")})`;

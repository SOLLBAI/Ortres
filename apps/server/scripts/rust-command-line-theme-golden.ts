// @effect-diagnostics nodeBuiltinImport:off globalConsole:off globalDate:off - Records what the real t3 theme commands print and leave behind.
import "./rust-golden-home.ts";
import {
  makeFolder,
  messageOf,
  plain,
  recordParsed,
  run,
  writeGolden,
} from "./rust-command-line-recorder.ts";

import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

const [target] = process.argv.slice(2);
if (target === undefined) throw new Error("Usage: rust-command-line-theme-golden.ts <output.json>");
const output = NodePath.resolve(target);

interface Step {
  /** Written before the command; `null` makes a folder. `{pid}` is a process that runs. */
  readonly files?: Readonly<Record<string, string | null>>;
  readonly args: ReadonlyArray<string>;
}

const theme = (name: string, more: object = {}) =>
  `${JSON.stringify({ name, appearance: "dark", canvas: "#1a1b26", accent: "#7aa2f7", ...more })}\n`;
const serverAt = (origin: string) =>
  JSON.stringify({
    version: 1,
    pid: "{pid}",
    port: 4888,
    origin,
    startedAt: "2026-01-01T00:00:00.000Z",
  }).replace('"{pid}"', "{pid}");
const settings = "home/userdata/settings.json";
const themes = "home/userdata/themes";

const flows: Readonly<Record<string, ReadonlyArray<Step>>> = {
  ids: [
    { args: ["theme", "show"] },
    { args: ["theme", "clear"] },
    { args: ["theme", "set", " ocean "] },
    { args: ["theme", "show"] },
    { args: ["theme", "set", "nope"] },
    { args: ["theme", "set", "Bad Id"] },
    { args: ["theme", "set", "light"] },
    { args: ["theme", "set", "t3-code"] },
    { args: ["theme", "set", "  "] },
    { args: ["theme", "clear"] },
    { args: ["theme", "show"] },
  ],
  files: [
    {
      files: { "app/nightfall.json": theme("Nightfall") },
      args: ["theme", "set", "app/nightfall.json"],
    },
    { args: ["theme", "show"] },
    { args: ["theme", "set", "ember"] },
    { args: ["theme", "set", "nightfall"] },
    {
      files: { "app/nightfall.json": `\uFEFF${theme("Later")}` },
      args: ["theme", "set", " app/nightfall.json"],
    },
    { args: ["theme", "set", "$/app/nightfall.json", "--id", "dusk"] },
    {
      files: { "user/home-theme.json": theme("Home") },
      args: ["theme", "set", "~/home-theme.json"],
    },
    {
      files: {
        " palettes/spaced.json": theme("Spaced"),
        "palettes/spaced.json": JSON.stringify({ name: "Junk" }),
      },
      args: ["theme", "set", " palettes/spaced.json"],
    },
    { args: ["theme", "set", "app/nightfall.json", "--id", "ocean"] },
    { args: ["theme", "set", "app/nightfall.json", "--id", "Night Fall"] },
    { args: ["theme", "set", "app/missing.json"] },
    { files: { "app/folder.json": null }, args: ["theme", "set", "app/folder.json"] },
    {
      files: { "app/junk.json": JSON.stringify({ name: "Junk" }) },
      args: ["theme", "set", "app/junk.json"],
    },
    {
      files: { "app/plain.json": JSON.stringify({ name: "Plain", appearance: "light" }) },
      args: ["theme", "set", "app/plain.json"],
    },
    {
      files: { [`${themes}/taken.json/notes.txt`]: "notes" },
      args: ["theme", "set", "app/nightfall.json", "--id", "taken"],
    },
    {
      files: { [`${themes}/dusk.json.rollback-1`]: "older" },
      args: ["theme", "set", "app/nightfall.json", "--id", "dusk"],
    },
    { args: ["theme", "show"] },
    { args: ["theme", "clear"] },
  ],
  settings: [
    {
      files: {
        [settings]:
          '{\n  // Mine\n  "defaultTheme": "iris",\n  "enableProviderUpdateChecks": false,\n  "newer": { "size": 1.0, "list": [1, 2,], "none": {} },\n}\n',
        "app/nightfall.json": theme("Nightfall"),
      },
      args: ["theme", "show"],
    },
    { args: ["theme", "set", "ocean"] },
    { args: ["theme", "clear"] },
    { files: { [settings]: " \n" }, args: ["theme", "set", "grove"] },
    { files: { [settings]: '{"defaultTheme":7}' }, args: ["theme", "show"] },
    { files: { [settings]: "[1]" }, args: ["theme", "set", "ocean"] },
    { args: ["theme", "set", "app/nightfall.json"] },
    { args: ["theme", "show"] },
    { args: ["theme", "clear"] },
  ],
  unreadable: [
    { files: { [settings]: null }, args: ["theme", "set", "ocean"] },
    { args: ["theme", "show"] },
  ],
  /** Without a named home. */
  dev: [
    { args: ["theme", "set", "ember"] },
    {
      files: { "user/.ortres/dev/server-runtime.json": serverAt("http://127.0.0.1:4888") },
      args: ["theme", "set", "ocean"],
    },
    { args: ["theme", "set", "iris", "--base-dir", "~/.ortres"] },
    {
      files: { "user/.ortres/userdata/server-runtime.json": serverAt("http://127.0.0.1:4889") },
      args: ["theme", "set", "grove"],
    },
  ],
};

/** Without Node's log lines, and with the paths of the default home alike too. */
const shown = (text: string, folder: string) =>
  plain(text, folder)
    .replace(/^\[[\d:.]+\] WARN [\s\S]*?^\}\n/gmu, "")
    .replace(/\.ortres[\\/][^\s'.)]*/gu, (path) => path.replace(/\\+/gu, "/"));

/** The settings and the published themes of every home, by path. */
const left = (folder: string) => {
  const found: Record<string, string> = {};
  for (const state of ["home/userdata", "user/.ortres/userdata", "user/.ortres/dev"]) {
    const names = [`${state}/settings.json`];
    const published = NodePath.join(folder, state, "themes");
    if (NodeFS.existsSync(published)) {
      names.push(...NodeFS.readdirSync(published).map((name) => `${state}/themes/${name}`));
    }
    for (const name of names.toSorted()) {
      const path = NodePath.join(folder, name);
      if (NodeFS.statSync(path, { throwIfNoEntry: false })?.isFile() !== true) continue;
      found[name] = plain(NodeFS.readFileSync(path, "utf8"), folder);
    }
  }
  return found;
};

const recordFlow = async (name: string, steps: ReadonlyArray<Step>) => {
  const folder = makeFolder(name);
  const user = NodePath.join(folder, "user");
  NodeFS.mkdirSync(user);
  const env = {
    HOME: user,
    USERPROFILE: user,
    ...(name === "dev" ? { ORTRES_HOME: "", T3CODE_HOME: "" } : {}),
  };
  const recorded = [];
  for (const { files = {}, args } of steps) {
    for (const [path, text] of Object.entries(files)) {
      const full = NodePath.join(folder, path);
      NodeFS.mkdirSync(text === null ? full : NodePath.dirname(full), { recursive: true });
      if (text !== null) NodeFS.writeFileSync(full, text.replace("{pid}", String(process.pid)));
    }
    const given = args.map((arg) => arg.replace("$", folder));
    const result = await run(given, folder, env);
    recorded.push({
      files,
      args,
      ...(result.code === 0
        ? { stdout: shown(result.stdout, folder) }
        : { message: shown(messageOf(result), folder) }),
      left: left(folder),
    });
  }
  return [name, recorded] as const;
};

const [parsed, ...recordedFlows] = await Promise.all([
  recordParsed([
    ["theme", "--help"],
    ["theme", "set", "--help"],
    ["theme", "clear", "--help"],
    ["theme", "show", "--help"],
    ["theme"],
    ["theme", "sett"],
    ["theme", "set"],
    ["theme", "set", "a", "b"],
    ["theme", "set", "--id"],
    ["theme", "show", "ocean"],
  ]),
  ...Object.entries(flows).map(([name, steps]) => recordFlow(name, steps)),
]);
writeGolden(output, { parsed, flows: Object.fromEntries(recordedFlows) });
console.log(`Recorded ${recordedFlows.length} flows`);

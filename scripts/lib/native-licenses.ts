// @effect-diagnostics nodeBuiltinImport:off globalConsole:off -- plain file work for a command line tool.
// The licence texts that the packages of the native app carry in `licenses`: Ortres's own,
// the fonts', and those of every crate in its programs, the kit's icons among them.
import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

/** The files of the folder, which checkPackage asks for. */
export const LICENSE_FILES = ["Ortres.txt", "Inter.txt", "Crates.txt"] as const;

/** A Rust program of the package: its workspace and its package there. */
export interface CrateRoot {
  readonly manifest: string;
  readonly name: string;
}

export const NATIVE_CRATE_ROOTS: ReadonlyArray<CrateRoot> = [
  { manifest: "rust/crates/ortres-app/Cargo.toml", name: "ortres-app" },
  { manifest: "rust/Cargo.toml", name: "ortresd" },
  { manifest: "native/agent-host/Cargo.toml", name: "m3-agent-host" },
  { manifest: "native/acp-mcp-bridge/Cargo.toml", name: "t3-acp-mcp-bridge" },
  { manifest: "native/resource-monitor/Cargo.toml", name: "t3-resource-monitor" },
];

interface CargoMetadata {
  readonly packages: ReadonlyArray<{
    readonly id: string;
    readonly name: string;
    readonly version: string;
    readonly license: string | null;
    readonly license_file: string | null;
    readonly manifest_path: string;
    /** `null` for a crate of this repository. */
    readonly source: string | null;
  }>;
  readonly resolve: {
    readonly nodes: ReadonlyArray<{
      readonly id: string;
      readonly deps: ReadonlyArray<{
        readonly pkg: string;
        readonly dep_kinds: ReadonlyArray<{ readonly kind: string | null }>;
      }>;
    }>;
  };
}

export interface Crate {
  readonly name: string;
  readonly version: string;
  readonly license: string | null;
  readonly texts: ReadonlyArray<string>;
}

const LICENSE_NAME = /^(?:licen[cs]e|copying|copyright|notice|unlicense)/i;

/** Licence files of the C or C++ sources that a crate builds in, below its own folder. */
const VENDORED_LICENSES: Readonly<Record<string, ReadonlyArray<string>>> = {
  "openh264-sys2": ["upstream/LICENSE"],
};

/** The crates from crates.io that `name` is linked with, by its normal dependencies. */
function cratesOf(metadata: CargoMetadata, name: string): ReadonlyArray<Crate> {
  const packages = new Map(metadata.packages.map((entry) => [entry.id, entry]));
  const nodes = new Map(metadata.resolve.nodes.map((node) => [node.id, node]));
  const root = metadata.packages.find((entry) => entry.source === null && entry.name === name);
  if (root === undefined) throw new Error(`There is no crate ${name} here.`);
  const reached = new Set([root.id]);
  // A set visits what is added to it while it is walked.
  for (const id of reached) {
    for (const { pkg, dep_kinds } of nodes.get(id)?.deps ?? []) {
      if (dep_kinds.some(({ kind }) => kind === null)) reached.add(pkg);
    }
  }
  return [...reached].flatMap((id) => {
    const entry = packages.get(id);
    if (entry === undefined || entry.source === null) return [];
    const folder = NodePath.dirname(entry.manifest_path);
    const files = new Set(
      NodeFS.readdirSync(folder, { withFileTypes: true })
        .filter((file) => file.isFile() && LICENSE_NAME.test(file.name))
        .map((file) => NodePath.join(folder, file.name)),
    );
    if (entry.license_file !== null) files.add(NodePath.resolve(folder, entry.license_file));
    for (const file of VENDORED_LICENSES[entry.name] ?? []) {
      files.add(NodePath.join(folder, file));
    }
    const texts = [...files]
      .toSorted()
      .map((file) => NodeFS.readFileSync(file, "utf8").replaceAll("\r\n", "\n").trim());
    return [{ name: entry.name, version: entry.version, license: entry.license, texts }];
  });
}

/**
 * One text for all of `crates`, each licence file once. A crate without one gets the standard text
 * of its licences from `spdxDir`, as far as that folder has them.
 */
export function renderCrateNotices(crates: ReadonlyArray<Crate>, spdxDir: string): string {
  const unique = new Map(crates.map((crate) => [`${crate.name} ${crate.version}`, crate]));
  const names = [...unique.keys()].toSorted();
  const texts = new Map<string, Array<string>>();
  const standard = new Set<string>();
  for (const name of names) {
    const { license, texts: files } = unique.get(name)!;
    for (const text of files) texts.set(text, [...(texts.get(text) ?? []), name]);
    if (files.length === 0) {
      for (const id of license?.match(/[A-Za-z0-9.+-]+/g) ?? []) standard.add(id);
    }
  }
  const sections = [
    "The programs of Ortres hold these crates from crates.io.",
    names.map((name) => `${name}: ${unique.get(name)!.license ?? "see its text below"}`).join("\n"),
    ...[...texts].map(([text, of]) => `${of.join(", ")}\n\n${text}`),
    ...[...standard].toSorted().flatMap((id) => {
      const file = NodePath.join(spdxDir, `${id}.json`);
      if (!NodeFS.existsSync(file)) return [];
      const { licenseText } = JSON.parse(NodeFS.readFileSync(file, "utf8")) as {
        licenseText: string;
      };
      return [`${id}, for the crates above that bring no text of their own\n\n${licenseText}`];
    }),
  ];
  return `${sections.join(`\n\n${"-".repeat(80)}\n\n`)}\n`;
}

/** Writes the `licenses` folder. Cargo fetches the crates that are not on this machine yet. */
export function writeNativeLicenses(input: {
  readonly repoRoot: string;
  readonly folder: string;
  readonly platform: "pc-windows-msvc" | "apple-darwin";
  readonly arch: "x64" | "arm64";
}): void {
  const { repoRoot, folder } = input;
  const target = `${input.arch === "x64" ? "x86_64" : "aarch64"}-${input.platform}`;
  const crates = NATIVE_CRATE_ROOTS.flatMap(({ manifest, name }) => {
    const output = NodeChildProcess.execFileSync(
      "cargo",
      [
        "metadata",
        "--locked",
        "--format-version",
        "1",
        "--filter-platform",
        target,
        "--manifest-path",
        NodePath.join(repoRoot, manifest),
      ],
      { encoding: "utf8", maxBuffer: 512 * 1024 * 1024, stdio: ["ignore", "pipe", "inherit"] },
    );
    return cratesOf(JSON.parse(output) as CargoMetadata, name);
  });
  const without = crates.filter((crate) => crate.license === null && crate.texts.length === 0);
  if (without.length > 0) {
    throw new Error(`No licence is stated by ${without.map((crate) => crate.name).join(", ")}.`);
  }
  NodeFS.mkdirSync(folder, { recursive: true });
  const copy = (from: string, to: (typeof LICENSE_FILES)[number]) =>
    NodeFS.copyFileSync(NodePath.join(repoRoot, from), NodePath.join(folder, to));
  copy("LICENSE", "Ortres.txt");
  copy("rust/crates/ortres-app/assets/fonts/OFL.txt", "Inter.txt");
  const spdxDir = NodePath.join(repoRoot, "third-party-licenses/spdx/v3.28.0");
  NodeFS.writeFileSync(NodePath.join(folder, "Crates.txt"), renderCrateNotices(crates, spdxDir));
  const count = new Set(crates.map((crate) => `${crate.name} ${crate.version}`)).size;
  console.log(`Wrote the licences of ${String(count)} crates to ${folder}.`);
}

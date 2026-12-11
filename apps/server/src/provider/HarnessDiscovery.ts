import {
  DiscoveredHarness as DiscoveredHarnessSchema,
  ProviderDriverKind,
  type DiscoveredHarness,
  type HarnessDiscoveryInput,
  type HarnessDiscoveryResult,
  type HarnessInstall,
} from "@ortres/contracts";
import * as HostProcess from "@ortres/shared/HostProcess";
import { resolveCommandPath, resolveCommandPaths } from "@ortres/shared/shell";
import * as Clock from "effect/Clock";
import * as Context from "effect/Context";
import * as DateTime from "effect/DateTime";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as Path from "effect/Path";
import * as Ref from "effect/Ref";
import * as Schema from "effect/Schema";
import * as Semaphore from "effect/Semaphore";

/**
 * Agent harnesses installed outside Ortres: CLIs on PATH, binaries bundled inside VS Code
 * extensions, desktop apps, and config folders. Detection is read-only and only runs `--version`,
 * so a harness that needs a terminal to start is never launched.
 */
export class HarnessDiscovery extends Context.Service<
  HarnessDiscovery,
  {
    readonly discover: (input: HarnessDiscoveryInput) => Effect.Effect<HarnessDiscoveryResult>;
  }
>()("ortres/provider/HarnessDiscovery") {}

interface HarnessCatalogueEntry {
  readonly id: string;
  readonly name: string;
  readonly vendor?: string;
  /** Absent while no adapter can run the harness in Ortres. */
  readonly driver?: ProviderDriverKind;
  readonly commands: ReadonlyArray<string>;
  /** `publisher.name`, lowercased. */
  readonly extensionIds: ReadonlyArray<string>;
  /** Executable names looked for inside a matched extension's `bin` folder. */
  readonly bundledBinaries: ReadonlyArray<string>;
  /** Arguments that start the executable as an ACP server, when the CLI supports it. */
  readonly acpArgs?: ReadonlyArray<string>;
  /** Home-relative config folders that prove the harness was used here. */
  readonly configHomes: ReadonlyArray<string>;
}

const catalogue: ReadonlyArray<HarnessCatalogueEntry> = [
  {
    id: "claude",
    name: "Claude Code",
    vendor: "Anthropic",
    driver: ProviderDriverKind.make("claudeAgent"),
    commands: ["claude"],
    extensionIds: [],
    bundledBinaries: ["claude"],
    configHomes: [".claude"],
  },
  {
    id: "codex",
    name: "Codex",
    vendor: "OpenAI",
    driver: ProviderDriverKind.make("codex"),
    commands: ["codex"],
    extensionIds: [],
    bundledBinaries: ["codex"],
    configHomes: [".codex"],
  },
  {
    id: "cursor",
    name: "Cursor Agent",
    vendor: "Anysphere",
    driver: ProviderDriverKind.make("cursor"),
    commands: ["cursor-agent"],
    extensionIds: [],
    bundledBinaries: [],
    configHomes: [".cursor"],
  },
  {
    id: "grok",
    name: "Grok",
    vendor: "xAI",
    driver: ProviderDriverKind.make("grok"),
    commands: ["grok"],
    extensionIds: [],
    bundledBinaries: [],
    configHomes: [".grok"],
  },
  {
    id: "opencode",
    name: "OpenCode",
    driver: ProviderDriverKind.make("opencode"),
    commands: ["opencode"],
    extensionIds: [],
    bundledBinaries: ["opencode"],
    configHomes: [".config/opencode"],
  },
  {
    id: "kiro",
    name: "Kiro",
    vendor: "AWS",
    driver: ProviderDriverKind.make("kiro"),
    commands: ["kiro-cli"],
    extensionIds: [],
    bundledBinaries: [],
    configHomes: [".kiro"],
  },
  {
    id: "pi",
    name: "Pi",
    vendor: "Parallel",
    driver: ProviderDriverKind.make("pi"),
    commands: ["pi"],
    extensionIds: [],
    bundledBinaries: [],
    configHomes: [".pi"],
  },
  {
    id: "omp",
    name: "OMP",
    driver: ProviderDriverKind.make("omp"),
    commands: ["omp"],
    extensionIds: [],
    bundledBinaries: [],
    configHomes: [],
  },
  {
    id: "muse",
    name: "Muse Code",
    driver: ProviderDriverKind.make("muse"),
    commands: ["muse"],
    extensionIds: [],
    bundledBinaries: [],
    configHomes: [],
  },
  {
    id: "cline",
    name: "Cline",
    vendor: "Cline",
    commands: ["cline"],
    extensionIds: ["saoudrizwan.claude-dev"],
    bundledBinaries: ["cline"],
    acpArgs: ["--acp"],
    configHomes: [".cline"],
  },
  {
    id: "kilo-code",
    name: "Kilo Code",
    vendor: "Kilo",
    commands: ["kilo"],
    extensionIds: ["kilocode.kilo-code"],
    bundledBinaries: ["kilo"],
    acpArgs: ["acp"],
    configHomes: [".kilo"],
  },
  {
    id: "command-code",
    name: "Command Code",
    vendor: "Command Code",
    commands: ["command-code", "commandcode"],
    extensionIds: ["commandcode.commandcode-vscode"],
    bundledBinaries: ["command-code", "commandcode"],
    acpArgs: ["acp"],
    configHomes: [".command-code"],
  },
  {
    id: "roo-code",
    name: "Roo Code",
    vendor: "Roo",
    commands: ["roo"],
    extensionIds: ["rooveterinaryinc.roo-cline"],
    bundledBinaries: ["roo"],
    configHomes: [],
  },
  {
    id: "continue",
    name: "Continue",
    vendor: "Continue",
    commands: ["cn"],
    extensionIds: ["continue.continue"],
    bundledBinaries: ["cn"],
    configHomes: [".continue"],
  },
  {
    id: "copilot",
    name: "GitHub Copilot",
    vendor: "GitHub",
    commands: ["copilot"],
    extensionIds: ["github.copilot-chat"],
    bundledBinaries: [],
    configHomes: [],
  },
  {
    id: "gemini",
    name: "Gemini CLI",
    vendor: "Google",
    commands: ["gemini"],
    extensionIds: [],
    bundledBinaries: [],
    configHomes: [".gemini"],
  },
  {
    id: "aider",
    name: "Aider",
    commands: ["aider"],
    extensionIds: [],
    bundledBinaries: [],
    configHomes: [".aider"],
  },
  {
    id: "goose",
    name: "Goose",
    vendor: "Block",
    commands: ["goose"],
    extensionIds: [],
    bundledBinaries: [],
    configHomes: [".config/goose"],
  },
  {
    id: "amp",
    name: "Amp",
    vendor: "Sourcegraph",
    commands: ["amp"],
    extensionIds: [],
    bundledBinaries: [],
    configHomes: [".config/amp"],
  },
  {
    id: "qwen",
    name: "Qwen Code",
    vendor: "Alibaba",
    commands: ["qwen"],
    extensionIds: [],
    bundledBinaries: [],
    configHomes: [".qwen"],
  },
  {
    id: "crush",
    name: "Crush",
    vendor: "Charm",
    commands: ["crush"],
    extensionIds: [],
    bundledBinaries: [],
    configHomes: [".config/crush"],
  },
  {
    id: "droid",
    name: "Droid",
    vendor: "Factory",
    commands: ["droid"],
    extensionIds: [],
    bundledBinaries: [],
    configHomes: [".factory"],
  },
];

/** VS Code-family extension folders, with the host name shown in the UI. */
export const extensionRoots = (
  home: string,
  platform: NodeJS.Platform,
  join: (parts: ReadonlyArray<string>) => string,
): ReadonlyArray<{ readonly root: string; readonly host: string }> => {
  const relative: ReadonlyArray<{ readonly dir: string; readonly host: string }> = [
    { dir: ".vscode/extensions", host: "VS Code" },
    { dir: ".vscode-insiders/extensions", host: "VS Code Insiders" },
    { dir: ".vscode-oss/extensions", host: "VSCodium" },
    { dir: ".cursor/extensions", host: "Cursor" },
    { dir: ".windsurf/extensions", host: "Windsurf" },
    { dir: ".trae/extensions", host: "Trae" },
  ];
  const roots = relative.map(({ dir, host }) => ({
    root: join([home, ...dir.split("/")]),
    host,
  }));
  // Older VS Code on macOS kept extensions outside the home folder.
  if (platform === "darwin") {
    roots.push({
      root: join([home, "Library", "Application Support", "Code", "Extensions"]),
      host: "VS Code",
    });
  }
  return roots;
};

export interface ExtensionManifest {
  readonly id: string;
  readonly name: string;
  readonly version?: string;
}

/** Reads only what identifies an extension; a broken manifest hides the folder. */
export function parseExtensionManifest(raw: string): ExtensionManifest | null {
  try {
    const parsed: unknown = JSON.parse(raw);
    if (parsed === null || typeof parsed !== "object") return null;
    const manifest = parsed as Record<string, unknown>;
    const publisher = typeof manifest.publisher === "string" ? manifest.publisher.trim() : "";
    const name = typeof manifest.name === "string" ? manifest.name.trim() : "";
    if (publisher.length === 0 || name.length === 0) return null;
    const version =
      typeof manifest.version === "string" && manifest.version.trim().length > 0
        ? manifest.version.trim()
        : undefined;
    const displayName =
      typeof manifest.displayName === "string" && manifest.displayName.trim().length > 0
        ? manifest.displayName.trim()
        : name;
    return {
      id: `${publisher}.${name}`.toLowerCase(),
      name: displayName,
      ...(version === undefined ? {} : { version }),
    };
  } catch {
    return null;
  }
}

/** Extension folders repeat across versions; the highest version wins. */
export function newestExtensions(
  manifests: ReadonlyArray<ExtensionManifest>,
): ReadonlyArray<ExtensionManifest> {
  const seen = new Map<string, ExtensionManifest>();
  for (const manifest of manifests) {
    const current = seen.get(manifest.id);
    if (current === undefined || compareVersions(manifest.version, current.version) > 0) {
      seen.set(manifest.id, manifest);
    }
  }
  return [...seen.values()];
}

/** Numeric comparison of dotted versions; a missing version sorts below any present one. */
export function compareVersions(left: string | undefined, right: string | undefined): number {
  if (left === right) return 0;
  if (left === undefined) return -1;
  if (right === undefined) return 1;
  const a = left.split(/[.-]/).map((part) => Number.parseInt(part, 10));
  const b = right.split(/[.-]/).map((part) => Number.parseInt(part, 10));
  for (let index = 0; index < Math.max(a.length, b.length); index += 1) {
    const difference = (a[index] ?? 0) - (b[index] ?? 0);
    if (Number.isNaN(difference)) return left.localeCompare(right);
    if (difference !== 0) return difference;
  }
  return 0;
}

const CACHE_TTL_MILLIS = 30_000;
const FRESH_SCAN_MIN_INTERVAL_MILLIS = 5_000;
const MAX_INSTALLS = 6;
const MAX_EXTENSION_FOLDERS = 2_000;

const addInstall = (
  found: Map<string, HarnessInstall[]>,
  harnessId: string,
  install: HarnessInstall,
) => {
  const installs = found.get(harnessId) ?? [];
  if (installs.length >= MAX_INSTALLS) return;
  if (
    installs.some((existing) => existing.kind === install.kind && existing.path === install.path)
  ) {
    return;
  }
  found.set(harnessId, [...installs, install]);
};

const extensionIdFor = (manifestId: string) => manifestId.toLowerCase();

const catalogueByExtensionId = new Map<string, HarnessCatalogueEntry>();
for (const entry of catalogue) {
  for (const extensionId of entry.extensionIds) {
    catalogueByExtensionId.set(extensionId, entry);
  }
}

const readManifest = Effect.fn("HarnessDiscovery.readManifest")(function* (
  packageJsonPath: string,
) {
  const fileSystem = yield* FileSystem.FileSystem;
  const raw = yield* fileSystem
    .readFileString(packageJsonPath)
    .pipe(Effect.orElseSucceed(() => ""));
  return raw.length === 0 ? null : parseExtensionManifest(raw);
});

/** npm's Windows shim launches a JS file; ACP must spawn the runtime without a shell. */
const shimScriptTarget = Effect.fn("HarnessDiscovery.shimScriptTarget")(function* (
  shimPath: string,
) {
  const fileSystem = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const raw = yield* fileSystem.readFileString(shimPath).pipe(Effect.orElseSucceed(() => ""));
  const relative = raw.match(/"%dp0%\\([^"]+)"\s+%\*/)?.[1];
  if (relative === undefined) return undefined;
  const scriptPath = path.join(path.dirname(shimPath), ...relative.split("\\"));
  return (yield* fileSystem.exists(scriptPath).pipe(Effect.orElseSucceed(() => false)))
    ? scriptPath
    : undefined;
});

const acpLaunch = Effect.fn("HarnessDiscovery.acpLaunch")(function* (
  executablePath: string,
  acpArgs: ReadonlyArray<string>,
) {
  const path = yield* Path.Path;
  const platform = yield* HostProcess.Platform;
  const extension = path.extname(executablePath).toLowerCase();
  if (platform === "win32" && (extension === ".cmd" || extension === ".bat")) {
    const scriptPath = yield* shimScriptTarget(executablePath);
    if (scriptPath === undefined) return undefined;
    const nodePath = yield* resolveCommandPath("node");
    return nodePath === null
      ? undefined
      : { command: nodePath, args: [scriptPath, ...acpArgs] as ReadonlyArray<string> };
  }
  return { command: executablePath, args: acpArgs };
});

const scanExtensions = Effect.fn("HarnessDiscovery.scanExtensions")(function* (input: {
  readonly roots: ReadonlyArray<{ readonly root: string; readonly host: string }>;
  readonly platform: NodeJS.Platform;
  readonly found: Map<string, HarnessInstall[]>;
}) {
  const fileSystem = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const folders = (yield* Effect.forEach(
    input.roots,
    ({ root, host }) =>
      fileSystem.readDirectory(root).pipe(
        Effect.orElseSucceed(() => [] as ReadonlyArray<string>),
        Effect.map((entries) => entries.map((entry) => ({ folder: path.join(root, entry), host }))),
      ),
    { concurrency: 6 },
  ))
    .flat()
    .slice(0, MAX_EXTENSION_FOLDERS);
  const manifests = (yield* Effect.forEach(
    folders,
    ({ folder, host }) =>
      readManifest(path.join(folder, "package.json")).pipe(
        Effect.map((manifest) => (manifest === null ? [] : [{ manifest, folder, host }])),
      ),
    { concurrency: 12 },
  )).flat();

  const newest = newestExtensions(manifests.map((entry) => entry.manifest));
  const newestManifests = new Set<ExtensionManifest>(newest);

  for (const { manifest, folder, host } of manifests) {
    if (!newestManifests.has(manifest)) continue;
    const entry = catalogueByExtensionId.get(extensionIdFor(manifest.id));
    if (entry === undefined) continue;
    addInstall(input.found, entry.id, {
      kind: "vscode-extension",
      host,
      path: folder,
      ...(manifest.version === undefined ? {} : { version: manifest.version }),
    });
    for (const binary of entry.bundledBinaries) {
      const candidates =
        input.platform === "win32"
          ? [
              path.join(folder, "bin", `${binary}.exe`),
              path.join(folder, "bin", `${binary}.cmd`),
              path.join(folder, "dist", "node_modules", ".bin", `${binary}.cmd`),
            ]
          : [
              path.join(folder, "bin", binary),
              path.join(folder, "dist", "node_modules", ".bin", binary),
            ];
      for (const candidate of candidates) {
        if (!(yield* fileSystem.exists(candidate).pipe(Effect.orElseSucceed(() => false)))) {
          continue;
        }
        addInstall(input.found, entry.id, {
          kind: "cli",
          host: `${host} extension`,
          path: candidate,
        });
        break;
      }
    }
  }
});

const scanPath = Effect.fn("HarnessDiscovery.scanPath")(function* (input: {
  readonly found: Map<string, HarnessInstall[]>;
}) {
  const path = yield* Path.Path;
  yield* Effect.forEach(
    catalogue,
    (entry) =>
      Effect.forEach(
        entry.commands,
        (command) =>
          Effect.gen(function* () {
            const matches = yield* resolveCommandPaths(command, {
              until: () => false,
            }).pipe(Effect.orElseSucceed(() => [] as ReadonlyArray<string>));
            const [first] = matches;
            if (first === undefined) return;
            addInstall(input.found, entry.id, {
              kind: "cli",
              host: path.basename(first),
              path: first,
            });
          }),
        { concurrency: 1, discard: true },
      ),
    { concurrency: 6, discard: true },
  );
});

/**
 * Folders where a CLI is often installed without being on the server's PATH: npm's global prefix,
 * bun, scoop, pipx/uv and a tool's own `~/.<tool>/bin`. Checked only for a harness that PATH did
 * not find, so a user whose shell PATH differs from the app's still gets an Enable button.
 */
export function userBinCandidates(input: {
  readonly home: string;
  readonly platform: NodeJS.Platform;
  readonly environment: NodeJS.ProcessEnv;
  readonly join: (parts: ReadonlyArray<string>) => string;
  readonly harnessId: string;
  readonly commands: ReadonlyArray<string>;
}): ReadonlyArray<string> {
  const { home, platform, environment, join, harnessId, commands } = input;
  const appData = environment.APPDATA?.trim();
  const npmPrefix = environment.npm_config_prefix?.trim();
  const toolHome = harnessId.split("-")[0] ?? harnessId;
  const folders =
    platform === "win32"
      ? [
          ...(appData === undefined || appData === "" ? [] : [join([appData, "npm"])]),
          ...(npmPrefix === undefined || npmPrefix === "" ? [] : [npmPrefix]),
          join([home, ".bun", "bin"]),
          join([home, "scoop", "shims"]),
          join([home, ".local", "bin"]),
          join([home, `.${toolHome}`, "bin"]),
        ]
      : [
          ...(npmPrefix === undefined || npmPrefix === "" ? [] : [join([npmPrefix, "bin"])]),
          join([home, ".npm-global", "bin"]),
          join([home, ".bun", "bin"]),
          join([home, ".local", "bin"]),
          join([home, `.${toolHome}`, "bin"]),
          "/opt/homebrew/bin",
          "/usr/local/bin",
        ];
  const names = commands.flatMap((command) =>
    platform === "win32" ? [`${command}.exe`, `${command}.cmd`] : [command],
  );
  return folders.flatMap((folder) => names.map((name) => join([folder, name])));
}

const scanUserBins = Effect.fn("HarnessDiscovery.scanUserBins")(function* (input: {
  readonly home: string;
  readonly platform: NodeJS.Platform;
  readonly environment: NodeJS.ProcessEnv;
  readonly join: (parts: ReadonlyArray<string>) => string;
  readonly found: Map<string, HarnessInstall[]>;
}) {
  const fileSystem = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  for (const entry of catalogue) {
    const installs = input.found.get(entry.id) ?? [];
    if (installs.some((install) => install.kind === "cli" || install.kind === "desktop-app")) {
      continue;
    }
    for (const candidate of userBinCandidates({
      ...input,
      harnessId: entry.id,
      commands: entry.commands,
    })) {
      if (!(yield* fileSystem.exists(candidate).pipe(Effect.orElseSucceed(() => false)))) continue;
      addInstall(input.found, entry.id, {
        kind: "cli",
        host: path.basename(candidate),
        path: candidate,
      });
      break;
    }
  }
});

const scanConfigHomes = Effect.fn("HarnessDiscovery.scanConfigHomes")(function* (input: {
  readonly home: string;
  readonly found: Map<string, HarnessInstall[]>;
}) {
  const fileSystem = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  yield* Effect.forEach(
    catalogue,
    (entry) =>
      Effect.forEach(
        entry.configHomes,
        (relative) => {
          const folder = path.join(input.home, ...relative.split("/"));
          return fileSystem.exists(folder).pipe(
            Effect.orElseSucceed(() => false),
            Effect.flatMap((exists) =>
              Effect.sync(() => {
                if (exists)
                  addInstall(input.found, entry.id, { kind: "config-folder", path: folder });
              }),
            ),
          );
        },
        { concurrency: 1, discard: true },
      ),
    { concurrency: 6, discard: true },
  );
});

const desktopBinaryCandidates = (input: {
  readonly platform: NodeJS.Platform;
  readonly environment: NodeJS.ProcessEnv;
  readonly join: (parts: ReadonlyArray<string>) => string;
}): ReadonlyArray<{
  readonly harnessId: string;
  readonly host: string;
  readonly path: string;
}> => {
  const { platform, environment, join } = input;
  const candidates: Array<{ harnessId: string; host: string; path: string }> = [];
  const localAppData = environment.LOCALAPPDATA?.trim();
  if (platform === "win32" && localAppData !== undefined) {
    candidates.push({
      harnessId: "opencode",
      host: "OpenCode desktop",
      path: join([localAppData, "Programs", "@opencodedesktop", "resources", "opencode-cli.exe"]),
    });
  }
  const programFiles = environment.ProgramFiles?.trim();
  if (platform === "win32" && programFiles !== undefined && programFiles !== "") {
    candidates.push({
      harnessId: "opencode",
      host: "OpenCode desktop",
      path: join([programFiles, "OpenCode", "resources", "opencode-cli.exe"]),
    });
  }
  return candidates;
};

const scanDesktopApps = Effect.fn("HarnessDiscovery.scanDesktopApps")(function* (input: {
  readonly platform: NodeJS.Platform;
  readonly environment: NodeJS.ProcessEnv;
  readonly join: (parts: ReadonlyArray<string>) => string;
  readonly found: Map<string, HarnessInstall[]>;
}) {
  const fileSystem = yield* FileSystem.FileSystem;
  for (const candidate of desktopBinaryCandidates(input)) {
    const exists = yield* fileSystem.exists(candidate.path).pipe(Effect.orElseSucceed(() => false));
    if (!exists) continue;
    addInstall(input.found, candidate.harnessId, {
      kind: "desktop-app",
      host: candidate.host,
      path: candidate.path,
    });
  }
});

const toHarnesses = (
  found: ReadonlyMap<string, ReadonlyArray<HarnessInstall>>,
  acpLaunches: ReadonlyMap<
    string,
    { readonly command: string; readonly args: ReadonlyArray<string> }
  >,
) => {
  const harnesses: DiscoveredHarness[] = [];
  for (const entry of catalogue) {
    const installs = found.get(entry.id);
    if (installs === undefined || installs.length === 0) continue;
    const version = installs
      .map((install) => install.version)
      .filter((value): value is string => value !== undefined)
      .toSorted((left, right) => compareVersions(right, left))[0];
    const acp = acpLaunches.get(entry.id);
    harnesses.push({
      id: entry.id,
      name: entry.name,
      ...(entry.vendor === undefined ? {} : { vendor: entry.vendor }),
      ...(entry.driver === undefined ? {} : { driver: entry.driver }),
      ...(acp === undefined ? {} : { acp: { command: acp.command, args: [...acp.args] } }),
      ...(version === undefined ? {} : { version }),
      installs,
    });
  }
  return harnesses.toSorted(
    (left, right) =>
      Number(right.driver !== undefined) - Number(left.driver !== undefined) ||
      left.name.localeCompare(right.name),
  );
};

const scanHarnesses = Effect.fn("HarnessDiscovery.scan")(function* () {
  const home = yield* HostProcess.HomeDirectory;
  const platform = yield* HostProcess.Platform;
  const environment = yield* HostProcess.Environment;
  const path = yield* Path.Path;
  const join = (parts: ReadonlyArray<string>) => path.join(...parts);

  const found = new Map<string, HarnessInstall[]>();
  const roots = extensionRoots(home, platform, join);
  yield* scanConfigHomes({ home, found });
  yield* scanDesktopApps({ platform, environment, join, found });
  yield* scanPath({ found });
  yield* scanUserBins({ home, platform, environment, join, found });
  // Extensions last: a bundled binary is the most specific evidence and is not repeated.
  yield* scanExtensions({ roots, platform, found });

  const acpLaunches = new Map<
    string,
    { readonly command: string; readonly args: ReadonlyArray<string> }
  >();
  for (const entry of catalogue) {
    if (entry.acpArgs === undefined) continue;
    const installs = found.get(entry.id);
    if (installs === undefined) continue;
    const executable =
      installs.find((install) => install.kind === "desktop-app") ??
      installs.find((install) => install.kind === "cli");
    if (executable === undefined) continue;
    const launch = yield* acpLaunch(executable.path, entry.acpArgs);
    if (launch !== undefined) acpLaunches.set(entry.id, launch);
  }

  const scannedAt = DateTime.formatIso(yield* DateTime.now);
  return {
    harnesses: toHarnesses(found, acpLaunches),
    scannedAt,
    scannedRoots: roots.map((entry) => entry.root),
  } satisfies HarnessDiscoveryResult;
});

const isDiscoveredHarness = Schema.is(DiscoveredHarnessSchema);

const cleanText = (value: string | undefined) => {
  const trimmed = value?.trim();
  return trimmed === undefined || trimmed.length === 0 ? undefined : trimmed;
};

/** Drops blank optional strings and any entry the RPC schema would reject while encoding. */
function sanitizeResult(result: HarnessDiscoveryResult): HarnessDiscoveryResult {
  const harnesses = result.harnesses
    .map((harness) => {
      const version = cleanText(harness.version);
      const installs = harness.installs
        .filter((install) => cleanText(install.path) !== undefined)
        .map((install) => {
          const host = cleanText(install.host);
          const installVersion = cleanText(install.version);
          return {
            kind: install.kind,
            path: install.path.trim(),
            ...(host === undefined ? {} : { host }),
            ...(installVersion === undefined ? {} : { version: installVersion }),
          };
        });
      const { version: _version, installs: _installs, ...rest } = harness;
      return { ...rest, ...(version === undefined ? {} : { version }), installs };
    })
    .filter(isDiscoveredHarness);
  return {
    ...result,
    harnesses,
    scannedRoots: result.scannedRoots.filter((root) => cleanText(root) !== undefined),
  };
}

export const make = Effect.fn("HarnessDiscovery.make")(function* (
  scan: ReturnType<typeof scanHarnesses> = scanHarnesses(),
) {
  const context = yield* Effect.context<FileSystem.FileSystem | Path.Path>();
  const cache = yield* Ref.make<
    Option.Option<{ readonly at: number; readonly result: HarnessDiscoveryResult }>
  >(Option.none());
  const scanLock = yield* Semaphore.make(1);

  const cachedResult = Effect.fn("HarnessDiscovery.cachedResult")(function* (
    input: HarnessDiscoveryInput,
  ) {
    const hit = Option.getOrUndefined(yield* Ref.get(cache));
    if (hit === undefined) return undefined;
    const now = yield* Clock.currentTimeMillis;
    const maxAge = input.fresh === true ? FRESH_SCAN_MIN_INTERVAL_MILLIS : CACHE_TTL_MILLIS;
    return now - hit.at < maxAge ? hit.result : undefined;
  });

  const discover = Effect.fn("HarnessDiscovery.discover")(function* (input: HarnessDiscoveryInput) {
    const cached = yield* cachedResult(input);
    if (cached !== undefined) return cached;
    return yield* scanLock.withPermits(1)(
      Effect.gen(function* () {
        const cached = yield* cachedResult(input);
        if (cached !== undefined) return cached;
        // A scan must never defect: a defect here tears down the client's whole RPC session.
        const result = yield* scan.pipe(
          Effect.map(sanitizeResult),
          Effect.provide(context),
          Effect.catchCause((cause) =>
            Effect.logWarning("Harness discovery failed", cause).pipe(
              Effect.andThen(DateTime.now),
              Effect.map((now): HarnessDiscoveryResult => ({
                harnesses: [],
                scannedAt: DateTime.formatIso(now),
                scannedRoots: [],
              })),
            ),
          ),
        );
        const at = yield* Clock.currentTimeMillis;
        yield* Ref.set(cache, Option.some({ at, result }));
        return result;
      }),
    );
  });

  return HarnessDiscovery.of({ discover });
});

export const layer = Layer.effect(HarnessDiscovery, make());

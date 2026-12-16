// @effect-diagnostics nodeBuiltinImport:off -- Marketplace installers own the app library files and provider boundaries.
// @effect-diagnostics globalDate:off
// @effect-diagnostics globalFetch:off
// @effect-diagnostics globalTimers:off
// @effect-diagnostics globalJsonInEffect:off
// @effect-diagnostics catchToIgnore:off
// @effect-diagnostics effectFnOpportunity:off
// @effect-diagnostics anyUnknownInErrorContext:off
// @effect-diagnostics missingEffectError:off
// @effect-diagnostics missingEffectContext:off
/* eslint-disable t3code/prefer-effect-fn -- service methods retain Effect.gen for readability */
import * as NodeChildProcess from "node:child_process";
import * as NodeCrypto from "node:crypto";
import * as NodeFSP from "node:fs/promises";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";
import { isDeepStrictEqual } from "node:util";
import {
  AGENT_PROFILE_DESCRIPTION_MAX_LENGTH,
  AGENT_PROFILE_INSTRUCTIONS_MAX_LENGTH,
  AGENT_PROFILE_NAME_MAX_LENGTH,
  effectiveMarketplaceScope,
  MarketplaceError,
  type MarketplaceInstallInput,
  type MarketplaceInstallation,
  MarketplaceItem,
  type MarketplaceSnapshot,
  type MarketplaceTestResult,
  type MarketplaceTool,
} from "@ortres/contracts";
import * as Context from "effect/Context";
import * as Deferred from "effect/Deferred";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Exit from "effect/Exit";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";
import * as PubSub from "effect/PubSub";
import * as Schema from "effect/Schema";
import * as Scope from "effect/Scope";
import * as Semaphore from "effect/Semaphore";
import * as Stream from "effect/Stream";

import * as AgentProfiles from "../agentProfiles/AgentProfileService.ts";
import * as ServerSecretStore from "../auth/ServerSecretStore.ts";
import * as HostProcess from "@ortres/shared/HostProcess";
import { windowsSystem32Path } from "@ortres/shared/windowsSystem";
import { findMarketplaceItem, MARKETPLACE_CATALOG } from "./catalog.ts";
import { syncSkillsToDirectory } from "../agentAssets/SkillLibrary.ts";

const STATE_FILE_NAME = "marketplace-state.json";
const SKILL_FILE_NAME = "SKILL.md";
const MAX_HEALTH_MESSAGE = 300;

interface StoredInstallation {
  readonly itemId: string;
  readonly version: string | null;
  readonly installedAt: string;
  readonly updatedAt: string;
  readonly enabled: boolean;
  readonly scope: MarketplaceInstallInput["scope"];
  readonly projectIds: ReadonlyArray<string>;
  readonly agentIds: ReadonlyArray<string>;
  readonly health: MarketplaceInstallation["health"];
  readonly healthMessage: string | null;
  readonly accountLabel: string | null;
  readonly configuredCredentialKeys: ReadonlyArray<string>;
  readonly tools: ReadonlyArray<MarketplaceTool & { readonly enabled: boolean }>;
  readonly lastCheckedAt: string | null;
}

interface MarketplaceState {
  readonly version: 1;
  readonly installations: Readonly<Record<string, StoredInstallation>>;
}

interface ManagerOptions {
  readonly homeDirectory?: string;
  readonly dataDirectory?: string;
  /** The shared library directory; takes precedence over `dataDirectory` when given. */
  readonly libraryDirectory?: string;
}

interface IntegrationCheck {
  readonly accountLabel: string;
  readonly message: string | null;
}

const EMPTY_STATE: MarketplaceState = { version: 1, installations: {} };

function dataDirectoryOf(options: ManagerOptions): string {
  const configured = options.dataDirectory?.trim();
  if (configured !== undefined && configured !== "") return configured;
  // An empty ORTRES_HOME is a server started without one: fall back, never use a cwd-relative path.
  const fromEnv = process.env.ORTRES_HOME?.trim();
  if (fromEnv !== undefined && fromEnv !== "") return fromEnv;
  const legacyHome = process.env.ORTRES_LEGACY_HOME?.trim();
  return legacyHome !== undefined && legacyHome !== ""
    ? legacyHome
    : NodePath.join(options.homeDirectory ?? NodeOS.homedir(), ".ortres");
}

function libraryDirectoryOf(options: ManagerOptions): string {
  const configured = options.libraryDirectory?.trim();
  if (configured !== undefined && configured !== "") return configured;
  return NodePath.join(dataDirectoryOf(options), "library");
}

function statePathOf(options: ManagerOptions): string {
  return NodePath.join(libraryDirectoryOf(options), STATE_FILE_NAME);
}

function slugOf(itemId: string): string {
  return itemId.slice(itemId.indexOf(":") + 1).replace(/[^a-zA-Z0-9._-]+/g, "-");
}

// The category is part of the key so an integration and an MCP server with the same
// slug (integration:github, mcp:github) never overwrite each other's credential.
function installationKey(itemId: string): string {
  return `marketplace-${itemId.replace(/[^a-zA-Z0-9._-]+/g, "-")}`;
}

// Earlier builds keyed every category by slug only. It is still read for existing installs
// and cleared on uninstall once no other item with the same slug remains.
function legacyInstallationKey(itemId: string): string {
  return `marketplace-${slugOf(itemId)}`;
}

function nowIso(): string {
  return new Date().toISOString();
}

function errorDetail(cause: unknown): string {
  return cause instanceof Error ? cause.message : String(cause);
}

function bounded(value: string): string {
  const trimmed = value.trim();
  return trimmed.length > MAX_HEALTH_MESSAGE
    ? `${trimmed.slice(0, MAX_HEALTH_MESSAGE - 1)}…`
    : trimmed;
}

function stringField(value: unknown, key: string): string | null {
  if (value === null || typeof value !== "object") return null;
  const field = Reflect.get(value, key);
  return typeof field === "string" && field.trim().length > 0 ? field.trim() : null;
}

function booleanField(value: unknown, key: string): boolean {
  return value !== null && typeof value === "object" && Reflect.get(value, key) === true;
}

function parseCredentials(input: ReadonlyArray<{ readonly key: string; readonly value: string }>) {
  const values: Record<string, string> = {};
  for (const entry of input) {
    const value = entry.value.trim();
    if (value !== "") values[entry.key] = value;
  }
  return values;
}

/**
 * Split the configure input into values to set and keys to clear. A credential submitted
 * with an empty value means "remove the saved secret for this key", not "leave it alone".
 */
function splitConfigureCredentials(
  input: ReadonlyArray<{ readonly key: string; readonly value: string }>,
) {
  const set: Record<string, string> = {};
  const clear = new Set<string>();
  for (const entry of input) {
    const value = entry.value.trim();
    if (value === "") clear.add(entry.key);
    else set[entry.key] = value;
  }
  return { set, clear };
}

type JsonFileRead =
  | { readonly kind: "missing" }
  | { readonly kind: "invalid"; readonly reason: string }
  | { readonly kind: "ok"; readonly value: unknown };

async function readJsonFile(path: string): Promise<JsonFileRead> {
  let raw: string;
  try {
    raw = await NodeFSP.readFile(path, "utf8");
  } catch (cause) {
    if ((cause as NodeJS.ErrnoException).code === "ENOENT") return { kind: "missing" };
    return { kind: "invalid", reason: errorDetail(cause) };
  }
  try {
    return { kind: "ok", value: JSON.parse(raw) as unknown };
  } catch (cause) {
    return { kind: "invalid", reason: errorDetail(cause) };
  }
}

async function pathExists(path: string): Promise<boolean> {
  try {
    await NodeFSP.access(path);
    return true;
  } catch {
    return false;
  }
}

async function writeJson(path: string, value: unknown, mode = 0o600): Promise<void> {
  await NodeFSP.mkdir(NodePath.dirname(path), { recursive: true });
  // Concurrent writers must not share a temp name, or one rename deletes the other's bytes.
  const temporary = `${path}.${process.pid}.${NodeCrypto.randomUUID()}.tmp`;
  await NodeFSP.writeFile(temporary, `${JSON.stringify(value, null, 2)}\n`, {
    encoding: "utf8",
    mode,
  });
  try {
    await NodeFSP.rename(temporary, path);
  } catch (cause) {
    await NodeFSP.rm(temporary, { force: true }).catch(() => undefined);
    throw cause;
  }
  await NodeFSP.chmod(path, mode).catch(() => undefined);
}

async function readState(options: ManagerOptions): Promise<MarketplaceState> {
  const result = await readJsonFile(statePathOf(options));
  if (result.kind === "missing") return EMPTY_STATE;
  if (result.kind === "invalid") {
    // A transient read failure must not turn into an empty state that later writes over real records.
    throw new Error(
      `The marketplace state file is unreadable and will not be overwritten: ${bounded(result.reason)}`,
    );
  }
  const parsed = result.value;
  if (parsed === null || typeof parsed !== "object" || Array.isArray(parsed)) {
    throw new Error("The marketplace state file is malformed and will not be overwritten.");
  }
  const installations = Reflect.get(parsed, "installations");
  if (installations === null || typeof installations !== "object" || Array.isArray(installations)) {
    throw new Error("The marketplace state file has no valid installations map.");
  }
  return {
    version: 1,
    installations: installations as Readonly<Record<string, StoredInstallation>>,
  };
}

async function writeState(options: ManagerOptions, state: MarketplaceState): Promise<void> {
  await writeJson(statePathOf(options), state);
}

function toInstallation(
  item: MarketplaceItem,
  stored: StoredInstallation | undefined,
): MarketplaceInstallation | null {
  if (stored === undefined) return null;
  return {
    itemId: item.id,
    version: stored.version,
    installedAt: stored.installedAt,
    updatedAt: stored.updatedAt,
    enabled: stored.enabled,
    scope: stored.scope,
    projectIds: [...stored.projectIds],
    agentIds: [...stored.agentIds],
    health: stored.health,
    healthMessage: stored.healthMessage,
    accountLabel: stored.accountLabel,
    configuredCredentialKeys: [...stored.configuredCredentialKeys],
    tools: stored.tools.map((tool) => ({
      name: tool.name,
      description: tool.description,
      enabled: tool.enabled,
    })),
    updateAvailable: item.version !== null && stored.version !== item.version,
    lastCheckedAt: stored.lastCheckedAt,
  };
}

function makeSnapshot(
  options: ManagerOptions,
  state: MarketplaceState,
  items: ReadonlyArray<MarketplaceItem> = MARKETPLACE_CATALOG,
): MarketplaceSnapshot {
  return {
    items: items.map((item) => ({
      ...item,
      installation: toInstallation(item, state.installations[item.id]),
    })),
    libraryPath: libraryDirectoryOf(options),
    checkedAt: nowIso(),
  };
}

/**
 * What ortresd needs to answer `marketplace.list` itself: the library it reads, and the catalog
 * as the RPC encodes it, or null when encoding would change a value so ortresd always defers.
 */
export function sidecarMarketplace(options: ManagerOptions) {
  const items = MARKETPLACE_CATALOG.map((item) => ({ ...item, installation: null }));
  const encoded = Schema.encodeOption(Schema.Array(MarketplaceItem))(items);
  return {
    libraryDir: libraryDirectoryOf(options),
    catalog:
      Option.isSome(encoded) && isDeepStrictEqual(encoded.value, items) ? encoded.value : null,
  };
}

async function fetchJson(
  url: string,
  init: RequestInit,
  timeoutMs = 12_000,
): Promise<{ readonly status: number; readonly body: unknown }> {
  let response: Response;
  try {
    response = await fetch(url, { ...init, signal: AbortSignal.timeout(timeoutMs) });
  } catch {
    throw new Error("The provider could not be reached.");
  }
  let body: unknown = null;
  try {
    body = (await response.json()) as unknown;
  } catch {
    body = null;
  }
  return { status: response.status, body };
}

function requireOk(status: number, body: unknown, provider: string): void {
  if (status < 200 || status >= 300) {
    const detail = stringField(body, "message") ?? stringField(body, "error_description");
    throw new Error(
      detail === null
        ? `${provider} rejected the credential (HTTP ${status}).`
        : `${provider} rejected the credential: ${detail}`,
    );
  }
}

async function testIntegration(item: MarketplaceItem, token: string): Promise<IntegrationCheck> {
  switch (item.id) {
    case "integration:github": {
      const response = await fetchJson("https://api.github.com/user", {
        headers: {
          Accept: "application/vnd.github+json",
          Authorization: `Bearer ${token}`,
          "User-Agent": "Ortres-Marketplace",
          "X-GitHub-Api-Version": "2022-11-28",
        },
      });
      requireOk(response.status, response.body, "GitHub");
      const login = stringField(response.body, "login");
      if (login === null) throw new Error("GitHub did not return an account identity.");
      return { accountLabel: `@${login}`, message: "Connected to GitHub." };
    }
    case "integration:gitlab": {
      const response = await fetchJson("https://gitlab.com/api/v4/user", {
        headers: { "PRIVATE-TOKEN": token, Accept: "application/json" },
      });
      requireOk(response.status, response.body, "GitLab");
      const username = stringField(response.body, "username");
      if (username === null) throw new Error("GitLab did not return an account identity.");
      return { accountLabel: `@${username}`, message: "Connected to GitLab." };
    }
    case "integration:slack": {
      const response = await fetchJson("https://slack.com/api/auth.test", {
        method: "POST",
        headers: {
          Authorization: `Bearer ${token}`,
          "Content-Type": "application/x-www-form-urlencoded",
        },
      });
      requireOk(response.status, response.body, "Slack");
      if (!booleanField(response.body, "ok")) {
        throw new Error(stringField(response.body, "error") ?? "Slack rejected the bot token.");
      }
      const team = stringField(response.body, "team");
      const user = stringField(response.body, "user");
      if (team === null && user === null) throw new Error("Slack did not return a workspace.");
      return {
        accountLabel: [team, user === null ? null : `@${user}`].filter(Boolean).join(" · "),
        message: "Connected to Slack.",
      };
    }
    case "integration:discord": {
      const response = await fetchJson("https://discord.com/api/v10/users/@me", {
        headers: { Authorization: `Bot ${token}`, Accept: "application/json" },
      });
      requireOk(response.status, response.body, "Discord");
      const username = stringField(response.body, "username");
      if (username === null) throw new Error("Discord did not return a bot identity.");
      return { accountLabel: `@${username}`, message: "Connected to Discord." };
    }
    case "integration:telegram": {
      const response = await fetchJson(
        `https://api.telegram.org/bot${encodeURIComponent(token)}/getMe`,
        { headers: { Accept: "application/json" } },
      );
      requireOk(response.status, response.body, "Telegram");
      if (!booleanField(response.body, "ok")) throw new Error("Telegram rejected the bot token.");
      const result =
        response.body !== null && typeof response.body === "object"
          ? Reflect.get(response.body, "result")
          : null;
      const username = stringField(result, "username");
      const name = stringField(result, "first_name");
      if (username === null && name === null) {
        throw new Error("Telegram did not return a bot identity.");
      }
      return {
        accountLabel: (username === null ? name : `@${username}`) as string,
        message: "Connected to Telegram.",
      };
    }
    case "integration:notion": {
      const response = await fetchJson("https://api.notion.com/v1/users/me", {
        headers: {
          Authorization: `Bearer ${token}`,
          "Notion-Version": "2022-06-28",
          Accept: "application/json",
        },
      });
      requireOk(response.status, response.body, "Notion");
      const name = stringField(response.body, "name");
      const type = stringField(response.body, "type");
      return {
        accountLabel: name ?? type ?? "Notion integration",
        message: "Connected to Notion.",
      };
    }
    case "integration:linear": {
      const response = await fetchJson("https://api.linear.app/graphql", {
        method: "POST",
        headers: {
          Authorization: token,
          "Content-Type": "application/json",
          Accept: "application/json",
        },
        body: JSON.stringify({ query: "query MarketplaceViewer { viewer { name email } }" }),
      });
      requireOk(response.status, response.body, "Linear");
      const data =
        response.body !== null && typeof response.body === "object"
          ? Reflect.get(response.body, "data")
          : null;
      const viewer = data !== null && typeof data === "object" ? Reflect.get(data, "viewer") : null;
      const name = stringField(viewer, "name") ?? stringField(viewer, "email");
      if (name === null) throw new Error("Linear did not return a viewer identity.");
      return { accountLabel: name, message: "Connected to Linear." };
    }
    default:
      throw new Error("This integration does not have a connection test yet.");
  }
}

interface RpcMessage {
  readonly id?: number;
  readonly result?: unknown;
  readonly error?: unknown;
}

function parseMcpResponse(message: RpcMessage): {
  readonly id: number;
  readonly result: unknown;
  readonly error: unknown;
} | null {
  return typeof message.id === "number"
    ? { id: message.id, result: message.result, error: message.error }
    : null;
}

function decodeTools(result: unknown): MarketplaceTool[] {
  if (result === null || typeof result !== "object") return [];
  const tools = Reflect.get(result, "tools");
  if (!Array.isArray(tools)) return [];
  return tools.flatMap((tool): MarketplaceTool[] => {
    const name = stringField(tool, "name");
    if (name === null) return [];
    return [{ name, description: stringField(tool, "description") }];
  });
}

function quoteForCmd(argument: string): string {
  if (/^[\w@./:=+-]+$/.test(argument)) return argument;
  if (/["%^&|<>!\r\n]/.test(argument)) {
    throw new Error("The MCP server command has an argument cmd.exe can't pass safely.");
  }
  return `"${argument}"`;
}

/**
 * Node refuses to spawn a `.cmd` file without a shell (EINVAL), so on Windows 
px` and 
pm` run
 * through cmd.exe with a quoted command line.
 */
export function stdioSpawnCommand(
  platform: string,
  command: string,
  args: ReadonlyArray<string>,
): { readonly file: string; readonly args: ReadonlyArray<string>; readonly verbatim: boolean } {
  if (platform !== "win32" || (command !== "npx" && command !== "npm")) {
    return { file: command, args, verbatim: false };
  }
  const line = [`${command}.cmd`, ...args].map(quoteForCmd).join(" ");
  return {
    file: windowsSystem32Path(process.env, "cmd.exe"),
    args: ["/d", "/s", "/c", `"${line}"`],
    verbatim: true,
  };
}

async function runStdioHandshake(
  command: string,
  args: ReadonlyArray<string>,
  env: Readonly<Record<string, string>>,
): Promise<ReadonlyArray<MarketplaceTool>> {
  const platform = HostProcess.Platform.defaultValue();
  const spawned = stdioSpawnCommand(platform, command, args);
  const child = NodeChildProcess.spawn(spawned.file, [...spawned.args], {
    env: { ...process.env, ...env },
    stdio: ["pipe", "pipe", "pipe"],
    windowsHide: true,
    windowsVerbatimArguments: spawned.verbatim,
  });
  // On Windows the server runs under cmd.exe and npx, so only taskkill /T reaches it.
  const stop = () => {
    if (platform !== "win32" || child.pid === undefined) {
      child.kill();
      return;
    }
    NodeChildProcess.spawn(
      windowsSystem32Path(process.env, "taskkill.exe"),
      ["/pid", String(child.pid), "/T", "/F"],
      { stdio: "ignore", windowsHide: true },
    ).on("error", () => child.kill());
  };
  child.stdin.setDefaultEncoding("utf8");
  child.stdout.setEncoding("utf8");

  return await new Promise<ReadonlyArray<MarketplaceTool>>((resolve, reject) => {
    let settled = false;
    let buffer = "";
    const finish = (outcome: ReadonlyArray<MarketplaceTool> | Error) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      stop();
      if (outcome instanceof Error) reject(outcome);
      else resolve(outcome);
    };
    const send = (message: unknown) => {
      child.stdin.write(`${JSON.stringify(message)}\n`);
    };
    const timer = setTimeout(
      () => finish(new Error("The MCP server did not answer the connection test in time.")),
      20_000,
    );
    child.on("error", () => finish(new Error("The MCP server command could not be started.")));
    child.on("exit", (code) => {
      if (!settled)
        finish(new Error(`The MCP server exited before responding (code ${code ?? "?"}).`));
    });
    child.stdout.on("data", (chunk: string) => {
      buffer += chunk;
      let newline = buffer.indexOf("\n");
      while (newline >= 0) {
        const line = buffer.slice(0, newline).trim();
        buffer = buffer.slice(newline + 1);
        if (line !== "") {
          let parsed: RpcMessage | null = null;
          try {
            parsed = JSON.parse(line) as RpcMessage;
          } catch {
            parsed = null;
          }
          if (parsed !== null) {
            const response = parseMcpResponse(parsed);
            if (response !== null && response.id === 1) {
              if (response.error !== undefined) {
                finish(new Error("The MCP server rejected the initialize handshake."));
              } else {
                send({ jsonrpc: "2.0", method: "notifications/initialized" });
                send({ jsonrpc: "2.0", id: 2, method: "tools/list", params: {} });
              }
            } else if (response !== null && response.id === 2) {
              if (response.error !== undefined) {
                finish(new Error("The MCP server did not expose a tool list."));
              } else {
                finish(decodeTools(response.result));
              }
            }
          }
        }
        newline = buffer.indexOf("\n");
      }
    });
    send({
      jsonrpc: "2.0",
      id: 1,
      method: "initialize",
      params: {
        protocolVersion: "2024-11-05",
        capabilities: {},
        clientInfo: { name: "ortres-marketplace", version: "1.0.0" },
      },
    });
  });
}

/** A remote server's headers with `${KEY}` filled from the credentials; a header missing one is left out. */
export function mcpRequestHeaders(
  headers: Readonly<Record<string, string>> | undefined,
  credentials: Readonly<Record<string, string>>,
): Record<string, string> {
  const filled: Record<string, string> = {};
  for (const [name, template] of Object.entries(headers ?? {})) {
    let complete = true;
    const value = template.replace(/\$\{([A-Za-z0-9_]+)\}/g, (_, key: string) => {
      const credential = credentials[key];
      if (credential === undefined) complete = false;
      return credential ?? "";
    });
    if (complete) filled[name] = value;
  }
  return filled;
}

interface McpHttpReply {
  readonly status: number;
  readonly message: RpcMessage | null;
}

/** Posts one JSON-RPC message and reads a JSON or Streamable HTTP SSE reply. */
async function postMcpHttp(
  url: string,
  headers: Readonly<Record<string, string>>,
  body: unknown,
): Promise<McpHttpReply> {
  let response: Response;
  try {
    response = await fetch(url, {
      method: "POST",
      headers: {
        ...headers,
        "Content-Type": "application/json",
        Accept: "application/json, text/event-stream",
      },
      body: JSON.stringify(body),
      signal: AbortSignal.timeout(20_000),
    });
  } catch {
    throw new Error("The provider could not be reached.");
  }
  let message: RpcMessage | null = null;
  try {
    if ((response.headers.get("content-type") ?? "").includes("text/event-stream")) {
      // Streamable HTTP wraps the JSON-RPC message in `data:` lines.
      for (const line of (await response.text()).split(/\r?\n/)) {
        if (!line.startsWith("data:")) continue;
        const parsed = JSON.parse(line.slice("data:".length).trim()) as unknown;
        if (typeof parsed === "object" && parsed !== null) {
          message = parsed as RpcMessage;
          if (typeof message.id === "number") break;
        }
      }
    } else {
      message = (await response.json()) as RpcMessage;
    }
  } catch {
    message = null;
  }
  return { status: response.status, message };
}

async function runHttpInitialize(
  url: string,
  headers: Readonly<Record<string, string>>,
): Promise<void> {
  const reply = await postMcpHttp(url, headers, {
    jsonrpc: "2.0",
    id: 1,
    method: "initialize",
    params: {
      protocolVersion: "2024-11-05",
      capabilities: {},
      clientInfo: { name: "ortres-marketplace", version: "1.0.0" },
    },
  });
  if (reply.status < 200 || reply.status >= 300) {
    throw new Error(`The MCP server rejected the connection (HTTP ${reply.status}).`);
  }
  const response = reply.message === null ? null : parseMcpResponse(reply.message);
  if (response === null || response.error !== undefined || response.result === undefined) {
    throw new Error("The MCP server did not complete the initialize handshake.");
  }
}

export class MarketplaceManager extends Context.Service<
  MarketplaceManager,
  {
    readonly list: () => Effect.Effect<MarketplaceSnapshot, MarketplaceError>;
    readonly install: (
      input: MarketplaceInstallInput,
    ) => Effect.Effect<MarketplaceSnapshot, MarketplaceError>;
    readonly configure: (input: {
      readonly itemId: string;
      readonly configuration: MarketplaceInstallInput["configuration"];
      readonly credentials: MarketplaceInstallInput["credentials"];
    }) => Effect.Effect<MarketplaceSnapshot, MarketplaceError>;
    readonly assign: (input: {
      readonly itemId: string;
      readonly scope: MarketplaceInstallInput["scope"];
      readonly projectIds: ReadonlyArray<string>;
      readonly agentIds: ReadonlyArray<string>;
    }) => Effect.Effect<MarketplaceSnapshot, MarketplaceError>;
    readonly setEnabled: (input: {
      readonly itemId: string;
      readonly enabled: boolean;
    }) => Effect.Effect<MarketplaceSnapshot, MarketplaceError>;
    readonly setTool: (input: {
      readonly itemId: string;
      readonly toolName: string;
      readonly enabled: boolean;
    }) => Effect.Effect<MarketplaceSnapshot, MarketplaceError>;
    readonly test: (itemId: string) => Effect.Effect<MarketplaceTestResult, MarketplaceError>;
    readonly update: (itemId: string) => Effect.Effect<MarketplaceSnapshot, MarketplaceError>;
    readonly uninstall: (itemId: string) => Effect.Effect<MarketplaceSnapshot, MarketplaceError>;
    /** Emits the current snapshot, then one per change to the state file or library. */
    readonly streamChanges: Stream.Stream<MarketplaceSnapshot>;
  }
>()("ortres/marketplace/MarketplaceManager") {}

const make = (options: ManagerOptions = {}) =>
  Effect.gen(function* () {
    const secrets = yield* ServerSecretStore.ServerSecretStore;
    const agentProfiles = yield* AgentProfiles.AgentProfileService;
    const fsService = yield* FileSystem.FileSystem;
    // state.json, mcp.json, and the skill folders are one library: every write holds this permit,
    // so a read-modify-write of a shared file cannot race another install and drop an entry.
    const writePermit = yield* Semaphore.make(1);
    const library = libraryDirectoryOf(options);
    const skillsDirectory = NodePath.join(library, "skills");
    const disabledDirectory = NodePath.join(library, ".marketplace-disabled");
    const templatesDirectory = NodePath.join(library, "agent-templates");
    const mcpConfigPath = NodePath.join(library, "mcp.json");
    // Kilo, OpenCode and Codex read skills from ~/.agents/skills, not the Claude plugin.
    const agentsSkillsDirectory = NodePath.join(
      options.homeDirectory ?? NodeOS.homedir(),
      ".agents",
      "skills",
    );
    const syncAgentSkills = () =>
      syncSkillsToDirectory({
        baseDirectory: dataDirectoryOf(options),
        targetDirectory: agentsSkillsDirectory,
      });

    const fsEffect = <A>(operation: () => Promise<A>) =>
      Effect.tryPromise({
        try: operation,
        catch: (cause) =>
          new MarketplaceError({
            detail: bounded(errorDetail(cause)) || "Marketplace operation failed.",
          }),
      });

    const withLibraryWrite = <A>(operation: () => Promise<A>) =>
      writePermit.withPermits(1)(fsEffect(operation));

    const readInstallation = (itemId: string) =>
      Effect.map(
        fsEffect(() => readState(options)),
        (state) => state.installations[itemId],
      );

    const saveSecret = (itemId: string, credentials: Readonly<Record<string, string>>) =>
      Effect.gen(function* () {
        const bytes = new TextEncoder().encode(JSON.stringify(credentials));
        yield* secrets.set(installationKey(itemId), bytes).pipe(
          Effect.mapError(
            () =>
              new MarketplaceError({
                detail: "Could not store the credential in the secure secret store.",
              }),
          ),
        );
      });

    const readSecret = (itemId: string) =>
      secrets.get(installationKey(itemId)).pipe(
        // Installs made before the key named the category still hold their credential under
        // the slug-only key, so read that until the item is reconfigured.
        Effect.filterOrElse(Option.isSome, () => secrets.get(legacyInstallationKey(itemId))),
        Effect.map((value) =>
          Option.match(value, {
            onNone: () => null,
            onSome: (bytes) => {
              try {
                const parsed = JSON.parse(new TextDecoder().decode(bytes)) as unknown;
                return parsed === null || typeof parsed !== "object"
                  ? null
                  : (parsed as Record<string, string>);
              } catch {
                return null;
              }
            },
          }),
        ),
        Effect.mapError(
          () =>
            new MarketplaceError({
              detail: "Could not read the integration credential from the secure secret store.",
            }),
        ),
      );

    const removeSecret = (itemId: string) =>
      Effect.gen(function* () {
        yield* secrets.remove(installationKey(itemId));
        // The legacy key was shared by every item with the same slug; keep it while another
        // installed item still reads through it.
        const state = yield* Effect.promise(() => readState(options));
        const shared = Object.keys(state.installations).some(
          (other) => other !== itemId && slugOf(other) === slugOf(itemId),
        );
        if (!shared) yield* secrets.remove(legacyInstallationKey(itemId));
      }).pipe(Effect.catch(() => Effect.void));

    const readMcpConfig = async (): Promise<Record<string, unknown>> => {
      const result = await readJsonFile(mcpConfigPath);
      if (result.kind === "missing") return { mcpServers: {} };
      if (result.kind === "invalid") {
        // A hand-edited syntax error must not read as an empty library that the next write replaces.
        throw new Error(
          `The library's mcp.json is unreadable and will not be overwritten: ${bounded(result.reason)}`,
        );
      }
      const parsed = result.value;
      if (parsed === null || typeof parsed !== "object" || Array.isArray(parsed)) {
        throw new Error("The library's mcp.json is malformed and will not be overwritten.");
      }
      const record = parsed as Record<string, unknown>;
      const servers =
        record.mcpServers !== null &&
        typeof record.mcpServers === "object" &&
        !Array.isArray(record.mcpServers)
          ? (record.mcpServers as Record<string, unknown>)
          : {};
      return { ...record, mcpServers: servers };
    };

    const writeMcpServer = async (
      item: MarketplaceItem,
      credentials: Readonly<Record<string, string>>,
      enabled: boolean,
    ): Promise<void> => {
      if (item.mcp === null) throw new Error("The catalog item has no MCP configuration.");
      const config = await readMcpConfig();
      const servers = config.mcpServers as Record<string, unknown>;
      const env: Record<string, string> = {};
      for (const required of item.mcp.requiredEnv) {
        const value = credentials[required.key];
        if (value !== undefined) env[required.key] = value;
      }
      const headers = mcpRequestHeaders(item.mcp.headers, credentials);
      servers[slugOf(item.id)] = {
        ...(item.mcp.transport === "stdio"
          ? {
              command: item.mcp.command,
              args: [...item.mcp.args],
              ...(Object.keys(env).length > 0 ? { env } : {}),
            }
          : {
              type: item.mcp.transport,
              url: item.mcp.url,
              ...(Object.keys(headers).length > 0 ? { headers } : {}),
            }),
        disabled: !enabled,
      };
      await writeJson(mcpConfigPath, config);
    };

    const removeMcpServer = async (itemId: string): Promise<void> => {
      const config = await readMcpConfig();
      const servers = config.mcpServers as Record<string, unknown>;
      delete servers[slugOf(itemId)];
      await writeJson(mcpConfigPath, config);
    };

    const skillDirectory = async (itemId: string): Promise<string> => {
      const slug = slugOf(itemId);
      const active = NodePath.join(skillsDirectory, slug);
      if (await pathExists(active)) return active;
      return NodePath.join(disabledDirectory, slug);
    };

    const writeSkill = async (item: MarketplaceItem, enabled: boolean): Promise<void> => {
      if (item.skill === null) throw new Error("The catalog item has no skill files.");
      const slug = slugOf(item.id);
      const target = NodePath.join(enabled ? skillsDirectory : disabledDirectory, slug);
      const other = NodePath.join(enabled ? disabledDirectory : skillsDirectory, slug);
      await NodeFSP.rm(other, { recursive: true, force: true });
      await NodeFSP.rm(target, { recursive: true, force: true });
      await NodeFSP.mkdir(target, { recursive: true });
      for (const file of item.skill.files) {
        const targetFile = NodePath.resolve(target, file.path);
        const relative = NodePath.relative(target, targetFile);
        if (relative.startsWith("..") || NodePath.isAbsolute(relative)) {
          throw new Error("The skill package contains an unsafe file path.");
        }
        await NodeFSP.mkdir(NodePath.dirname(targetFile), { recursive: true });
        await NodeFSP.writeFile(targetFile, file.contents, "utf8");
      }
      await syncAgentSkills();
    };

    const setSkillEnabled = async (itemId: string, enabled: boolean): Promise<void> => {
      const slug = slugOf(itemId);
      const active = NodePath.join(skillsDirectory, slug);
      const disabled = NodePath.join(disabledDirectory, slug);
      if (enabled) {
        if (!(await pathExists(active)) && (await pathExists(disabled))) {
          await NodeFSP.mkdir(skillsDirectory, { recursive: true });
          await NodeFSP.rename(disabled, active);
        }
      } else if (await pathExists(active)) {
        await NodeFSP.mkdir(disabledDirectory, { recursive: true });
        await NodeFSP.rm(disabled, { recursive: true, force: true });
        await NodeFSP.rename(active, disabled);
      }
      await syncAgentSkills();
    };

    /**
     * Whether the folder still holds exactly what Marketplace wrote for this item.
     * A stale record (the folder was removed elsewhere and the user added their own
     * skill under the same name) must not let uninstall delete the user's copy.
     */
    const skillFolderMatchesCatalog = async (item: MarketplaceItem): Promise<boolean> => {
      if (item.skill === null) return false;
      const slug = slugOf(item.id);
      for (const folder of [skillsDirectory, disabledDirectory]) {
        const root = NodePath.join(folder, slug);
        if (!(await pathExists(root))) continue;
        for (const file of item.skill.files) {
          const target = NodePath.resolve(root, file.path);
          const relative = NodePath.relative(root, target);
          if (relative.startsWith("..") || NodePath.isAbsolute(relative)) return false;
          const contents = await NodeFSP.readFile(target, "utf8").catch(() => null);
          if (contents !== file.contents) return false;
        }
        return true;
      }
      return true;
    };

    const removeSkill = async (item: MarketplaceItem): Promise<void> => {
      if (!(await skillFolderMatchesCatalog(item))) return;
      const slug = slugOf(item.id);
      await NodeFSP.rm(NodePath.join(skillsDirectory, slug), { recursive: true, force: true });
      await NodeFSP.rm(NodePath.join(disabledDirectory, slug), { recursive: true, force: true });
      await syncAgentSkills();
    };

    const writeTemplate = async (item: MarketplaceItem): Promise<void> => {
      if (item.agentTemplate === null) throw new Error("The catalog item has no agent template.");
      const payload = {
        id: item.id,
        name: item.name,
        version: item.version,
        ...item.agentTemplate,
      } satisfies Record<string, unknown>;
      await writeJson(NodePath.join(templatesDirectory, `${slugOf(item.id)}.json`), payload);
    };

    // The library is shared with skills and servers the user adds by hand. Marketplace replaces
    // only what its state says it installed; a same-named entry it has no record of is the user's.
    const foreignEntry = async (item: MarketplaceItem): Promise<string | null> => {
      const slug = slugOf(item.id);
      if (item.category === "skill" && (await pathExists(NodePath.join(skillsDirectory, slug)))) {
        return `The skill library already has a skill named "${slug}" that Marketplace did not install. Rename or remove it, then install again.`;
      }
      if (
        item.category === "mcp" &&
        Object.hasOwn((await readMcpConfig()).mcpServers as object, slug)
      ) {
        return `The library's mcp.json already has a server named "${slug}" that Marketplace did not install. Rename or remove it, then install again.`;
      }
      return null;
    };

    const removeTemplate = async (itemId: string): Promise<void> => {
      const active = NodePath.join(templatesDirectory, `${slugOf(itemId)}.json`);
      await NodeFSP.rm(active, { force: true });
    };

    const discoverMcpTools = Effect.fn("MarketplaceManager.discoverMcpTools")(function* (
      item: MarketplaceItem,
      credentials: Readonly<Record<string, string>>,
    ) {
      if (item.mcp === null) {
        return yield* new MarketplaceError({ detail: "This resource has no MCP configuration." });
      }
      const tools = yield* fsEffect(async () => {
        if (item.mcp?.transport === "stdio") {
          if (item.mcp.command === null) {
            throw new Error("The MCP server has no command to start.");
          }
          return runStdioHandshake(item.mcp.command, item.mcp.args, credentials);
        }
        if (item.mcp?.url === null || item.mcp?.url === undefined) {
          throw new Error("The remote MCP server has no URL.");
        }
        await runHttpInitialize(item.mcp.url, mcpRequestHeaders(item.mcp.headers, credentials));
        // This build validates the HTTP handshake but only lists tools over stdio;
        // seed the catalog's declared tools so the user can still turn them off.
        return [...(item.mcp.tools ?? [])];
      });
      return [...tools];
    });

    const runIntegrationTest = Effect.fn("MarketplaceManager.runIntegrationTest")(function* (
      item: MarketplaceItem,
      token: string,
    ) {
      return yield* fsEffect(() => testIntegration(item, token));
    });

    const saveUpdatedState = (
      itemId: string,
      update: (current: StoredInstallation | undefined) => StoredInstallation | null,
    ) =>
      writePermit.withPermits(1)(
        Effect.gen(function* () {
          const state = yield* fsEffect(() => readState(options));
          const current = state.installations[itemId];
          const next = update(current);
          const installations = { ...state.installations };
          if (next === null) delete installations[itemId];
          else installations[itemId] = next;
          yield* fsEffect(() => writeState(options, { version: 1, installations }));
          return makeSnapshot(options, { version: 1, installations });
        }),
      );

    const list: MarketplaceManager["Service"]["list"] = () =>
      Effect.gen(function* () {
        const state = yield* fsEffect(() => readState(options));
        return makeSnapshot(options, state);
      });

    // The marketplace state and library can change outside this server (CLI, another client),
    // so watch the disk and publish a fresh snapshot to subscribed clients.
    const changes = yield* PubSub.sliding<MarketplaceSnapshot>(1);
    const watcherScope = yield* Scope.make("sequential");
    yield* Effect.addFinalizer(() => Scope.close(watcherScope, Exit.void));
    const watcherReady = yield* Deferred.make<void>();

    const publishCurrent = Effect.gen(function* () {
      const state = yield* fsEffect(() => readState(options));
      yield* PubSub.publish(changes, makeSnapshot(options, state)).pipe(Effect.asVoid);
    }).pipe(Effect.ignoreCause({ log: true }));

    yield* Effect.gen(function* () {
      yield* fsService
        .makeDirectory(library, { recursive: true })
        .pipe(Effect.ignoreCause({ log: true }));
      yield* fsEffect(() => syncAgentSkills()).pipe(Effect.ignoreCause({ log: true }));
      const ready = yield* Deferred.make<void>();
      const markReady = () => {
        Deferred.doneUnsafe(ready, Exit.void);
        Deferred.doneUnsafe(watcherReady, Exit.void);
      };
      const events = fsService.watch(library, { onReady: markReady }).pipe(
        Stream.as(undefined),
        Stream.catchIf(
          (error) => error.reason._tag === "NotFound",
          () => Stream.empty,
        ),
        Stream.ignoreCause({ log: true }),
        Stream.ensuring(Effect.sync(markReady)),
      );
      yield* Stream.merge(events, Stream.fromEffect(Deferred.await(ready))).pipe(
        // A save emits several events, and fs.watch can fire before content is flushed.
        Stream.debounce(Duration.millis(150)),
        Stream.runForEach(() => publishCurrent),
      );
    }).pipe(
      Effect.ignoreCause({ log: true }),
      Effect.ensuring(Deferred.succeed(watcherReady, undefined).pipe(Effect.asVoid)),
      Effect.forkIn(watcherScope),
      Effect.asVoid,
    );

    const streamChanges: Stream.Stream<MarketplaceSnapshot> = Stream.unwrap(
      Effect.gen(function* () {
        // Subscribe only after the watcher is registered, so no change slips between the
        // initial snapshot and the first event.
        yield* Deferred.await(watcherReady);
        const subscription = yield* PubSub.subscribe(changes);
        const state = yield* fsEffect(() => readState(options)).pipe(
          Effect.orElseSucceed(() => EMPTY_STATE),
        );
        return Stream.concat(
          Stream.make(makeSnapshot(options, state)),
          Stream.fromSubscription(subscription),
        );
      }),
    );

    // Uninstalling keeps the profile, and a later install reuses it, so user edits survive both.
    const installAgentProfile = (item: MarketplaceItem) =>
      Effect.gen(function* () {
        const name = item.name.slice(0, AGENT_PROFILE_NAME_MAX_LENGTH).trim();
        const { profiles } = yield* agentProfiles.list;
        if (profiles.some((profile) => profile.file.name === name)) {
          return {
            ok: true,
            message:
              "Template installed. Its agent profile is in Settings; assign its recommended capabilities.",
          };
        }
        yield* agentProfiles.create({
          name,
          description: item.summary.slice(0, AGENT_PROFILE_DESCRIPTION_MAX_LENGTH),
          instructions: (item.agentTemplate?.instructions ?? "").slice(
            0,
            AGENT_PROFILE_INSTRUCTIONS_MAX_LENGTH,
          ),
        });
        return {
          ok: true,
          message:
            "Template installed as an agent profile. Assign its recommended capabilities before use.",
        };
      }).pipe(
        // The template files are on disk even when the profile cannot be created, so report the
        // failure in health instead of calling the install a success.
        Effect.catch((error) =>
          Effect.succeed({
            ok: false,
            message: `Template installed, but its agent profile was not created: ${error.message}`,
          }),
        ),
      );

    const install: MarketplaceManager["Service"]["install"] = (input) =>
      Effect.gen(function* () {
        const item = findMarketplaceItem(input.itemId);
        if (item === undefined) {
          return yield* new MarketplaceError({ detail: "This marketplace item no longer exists." });
        }
        if ((yield* readInstallation(item.id)) === undefined) {
          const conflict = yield* fsEffect(() => foreignEntry(item));
          if (conflict !== null) return yield* new MarketplaceError({ detail: conflict });
        }
        let credentials = parseCredentials(input.credentials);
        let health: StoredInstallation["health"] =
          item.category === "integration" || item.category === "mcp" ? "needs-setup" : "ready";
        let healthMessage: string | null = null;
        let accountLabel: string | null = null;
        let tools: StoredInstallation["tools"] = [];

        if (item.category === "integration") {
          const required = item.integration?.credentials.filter((field) => field.required) ?? [];
          const missing = required.filter((field) => credentials[field.key] === undefined);
          if (missing.length > 0) {
            return yield* new MarketplaceError({
              detail: `Missing required credential: ${missing.map((field) => field.label).join(", ")}.`,
            });
          }
          const token = credentials.token;
          const checked = yield* runIntegrationTest(item, token);
          yield* saveSecret(item.id, credentials);
          health = "connected";
          healthMessage = checked.message;
          accountLabel = checked.accountLabel;
        }

        if (item.category === "mcp") {
          // Keep a stored token when the form supplies none, instead of rewriting mcp.json
          // without env and leaving a previously connected server broken.
          const storedSecret = yield* readSecret(item.id);
          credentials = storedSecret === null ? credentials : { ...storedSecret, ...credentials };
          const required = item.mcp?.requiredEnv.filter((field) => field.required) ?? [];
          const missing = required.filter((field) => credentials[field.key] === undefined);
          if (missing.length > 0) {
            return yield* new MarketplaceError({
              detail: `Missing required credential: ${missing.map((field) => field.label).join(", ")}.`,
            });
          }
          if (Object.keys(credentials).length > 0) {
            yield* saveSecret(item.id, credentials);
          }
          yield* withLibraryWrite(() => writeMcpServer(item, credentials, true));
          health = "ready";
          healthMessage = "Configuration saved. Test the server to discover tools.";
        }

        if (item.category === "skill") {
          yield* withLibraryWrite(() => writeSkill(item, true));
          healthMessage = "Installed in the shared app skill library.";
        }

        if (item.category === "agent-template") {
          yield* withLibraryWrite(() => writeTemplate(item));
          const profile = yield* installAgentProfile(item);
          health = profile.ok ? "ready" : "error";
          healthMessage = profile.message;
        }

        const timestamp = nowIso();
        const scope = effectiveMarketplaceScope(item.category, input.scope);
        const snapshot = yield* saveUpdatedState(item.id, (current) => ({
          itemId: item.id,
          version: item.version,
          installedAt: current?.installedAt ?? timestamp,
          updatedAt: timestamp,
          enabled: true,
          scope,
          projectIds: scope === "project" ? [...input.projectIds] : [],
          agentIds: scope === "agent" ? [...input.agentIds] : [],
          health,
          healthMessage,
          accountLabel,
          configuredCredentialKeys: Object.keys(credentials),
          tools,
          lastCheckedAt: health === "connected" ? timestamp : null,
        }));
        return snapshot;
      });

    const configure: MarketplaceManager["Service"]["configure"] = (input) =>
      Effect.gen(function* () {
        const item = findMarketplaceItem(input.itemId);
        if (item === undefined) {
          return yield* new MarketplaceError({ detail: "This marketplace item no longer exists." });
        }
        const current = yield* readInstallation(item.id);
        if (current === undefined) {
          return yield* new MarketplaceError({
            detail: "Install this resource before configuring it.",
          });
        }
        const { set, clear } = splitConfigureCredentials(input.credentials);
        const storedSecret = yield* readSecret(item.id);
        const baseSecret = storedSecret === null ? {} : { ...storedSecret };
        for (const key of clear) delete baseSecret[key];
        const credentials = { ...baseSecret, ...set };
        let health = current.health;
        let healthMessage = current.healthMessage;
        let accountLabel = current.accountLabel;
        let lastCheckedAt = current.lastCheckedAt;

        if (item.category === "integration") {
          const token = set.token;
          if (token === undefined && clear.has("token") === false) {
            return yield* new MarketplaceError({
              detail: "Enter a new credential to reconnect this integration.",
            });
          }
          if (token !== undefined) {
            const checked = yield* runIntegrationTest(item, token);
            health = "connected";
            healthMessage = checked.message;
            accountLabel = checked.accountLabel;
            lastCheckedAt = nowIso();
          } else if (clear.has("token")) {
            health = "needs-setup";
            healthMessage = "Add a credential to connect this integration.";
            accountLabel = null;
          }
          yield* saveSecret(item.id, credentials);
        } else if (item.category === "mcp") {
          yield* saveSecret(item.id, credentials);
          yield* withLibraryWrite(() => writeMcpServer(item, credentials, current.enabled));
          const missing = (item.mcp?.requiredEnv ?? []).filter(
            (field) => field.required && credentials[field.key] === undefined,
          );
          if (!current.enabled) {
            health = "disabled";
            healthMessage = "Disabled in the marketplace.";
          } else if (missing.length > 0) {
            health = "needs-setup";
            healthMessage = `Missing ${missing.map((field) => field.label).join(", ")}.`;
          } else {
            health = "ready";
            healthMessage = "Configuration saved. Test the server to discover tools.";
          }
        } else if (item.category === "skill") {
          yield* withLibraryWrite(() => writeSkill(item, current.enabled));
          health = current.enabled ? "ready" : "disabled";
          healthMessage = current.enabled
            ? "Skill files refreshed."
            : "Disabled in the marketplace.";
        } else {
          yield* withLibraryWrite(() => writeTemplate(item));
          health = current.enabled ? "ready" : "disabled";
          healthMessage = current.enabled
            ? "Template configuration refreshed."
            : "Disabled in the marketplace.";
        }

        return yield* saveUpdatedState(item.id, (stored) =>
          stored === undefined
            ? null
            : {
                ...stored,
                updatedAt: nowIso(),
                health,
                healthMessage,
                accountLabel,
                configuredCredentialKeys: Object.keys(credentials),
                lastCheckedAt,
              },
        );
      });

    const assign: MarketplaceManager["Service"]["assign"] = (input) =>
      Effect.gen(function* () {
        const current = yield* readInstallation(input.itemId);
        if (current === undefined) {
          return yield* new MarketplaceError({ detail: "This resource is not installed." });
        }
        const item = findMarketplaceItem(input.itemId);
        const scope =
          item === undefined ? input.scope : effectiveMarketplaceScope(item.category, input.scope);
        if (scope === "project" && input.projectIds.length === 0) {
          return yield* new MarketplaceError({
            detail: "Select at least one project for this scope.",
          });
        }
        if (scope === "agent" && input.agentIds.length === 0) {
          return yield* new MarketplaceError({
            detail: "Select at least one agent for this scope.",
          });
        }
        return yield* saveUpdatedState(input.itemId, (stored) =>
          stored === undefined
            ? null
            : {
                ...stored,
                updatedAt: nowIso(),
                scope,
                projectIds: scope === "project" ? [...input.projectIds] : [],
                agentIds: scope === "agent" ? [...input.agentIds] : [],
              },
        );
      });

    const setEnabled: MarketplaceManager["Service"]["setEnabled"] = (input) =>
      Effect.gen(function* () {
        const item = findMarketplaceItem(input.itemId);
        const current = yield* readInstallation(input.itemId);
        if (item === undefined || current === undefined) {
          return yield* new MarketplaceError({ detail: "This resource is not installed." });
        }
        let healthWhenEnabled: StoredInstallation["health"] = "ready";
        let messageWhenEnabled = "Enabled in the marketplace.";
        if (item.category === "mcp") {
          const credentials = (yield* readSecret(item.id)) ?? {};
          yield* withLibraryWrite(() => writeMcpServer(item, credentials, input.enabled));
          const missing = (item.mcp?.requiredEnv ?? []).filter(
            (field) => field.required && credentials[field.key] === undefined,
          );
          if (missing.length > 0) {
            healthWhenEnabled = "needs-setup";
            messageWhenEnabled = `Missing ${missing.map((field) => field.label).join(", ")}.`;
          } else if (current.health === "connected") {
            healthWhenEnabled = "connected";
            messageWhenEnabled = current.healthMessage ?? "Connected.";
          } else {
            messageWhenEnabled = "Configuration saved. Test the server to discover tools.";
          }
        } else if (item.category === "skill") {
          yield* withLibraryWrite(() => setSkillEnabled(item.id, input.enabled));
        } else if (item.category === "integration") {
          const credentials = yield* readSecret(item.id);
          if (credentials?.token === undefined) {
            healthWhenEnabled = "needs-setup";
            messageWhenEnabled = "Add a credential to connect this integration.";
          } else if (current.health === "connected") {
            healthWhenEnabled = "connected";
            messageWhenEnabled = current.healthMessage ?? "Connected.";
          } else {
            messageWhenEnabled = "Test the integration to verify the saved credential.";
          }
        }
        return yield* saveUpdatedState(input.itemId, (stored) =>
          stored === undefined
            ? null
            : {
                ...stored,
                updatedAt: nowIso(),
                enabled: input.enabled,
                health: input.enabled ? healthWhenEnabled : "disabled",
                healthMessage: input.enabled ? messageWhenEnabled : "Disabled in the marketplace.",
              },
        );
      });

    const setTool: MarketplaceManager["Service"]["setTool"] = (input) =>
      Effect.gen(function* () {
        const current = yield* readInstallation(input.itemId);
        if (current === undefined) {
          return yield* new MarketplaceError({ detail: "This MCP server is not installed." });
        }
        if (!current.tools.some((tool) => tool.name === input.toolName)) {
          return yield* new MarketplaceError({ detail: "The server did not discover that tool." });
        }
        return yield* saveUpdatedState(input.itemId, (stored) =>
          stored === undefined
            ? null
            : {
                ...stored,
                updatedAt: nowIso(),
                tools: stored.tools.map((tool) =>
                  tool.name === input.toolName ? { ...tool, enabled: input.enabled } : tool,
                ),
              },
        );
      });

    const test: MarketplaceManager["Service"]["test"] = (itemId) =>
      Effect.gen(function* () {
        const item = findMarketplaceItem(itemId);
        const current = yield* readInstallation(itemId);
        if (item === undefined || current === undefined) {
          return yield* new MarketplaceError({ detail: "This resource is not installed." });
        }
        if (!current.enabled) {
          return {
            health: "disabled" as const,
            message: "Enable this resource before testing it.",
            accountLabel: current.accountLabel,
            tools: current.tools,
            checkedAt: nowIso(),
          };
        }

        let result: MarketplaceTestResult;
        if (item.category === "integration") {
          const credentials = yield* readSecret(item.id);
          const token = credentials?.token;
          if (token === undefined) {
            result = {
              health: "needs-setup",
              message: "Add a credential to connect this integration.",
              accountLabel: null,
              tools: [],
              checkedAt: nowIso(),
            };
          } else {
            const checked = yield* runIntegrationTest(item, token);
            result = {
              health: "connected",
              message: checked.message,
              accountLabel: checked.accountLabel,
              tools: [],
              checkedAt: nowIso(),
            };
          }
        } else if (item.category === "mcp") {
          const credentials = (yield* readSecret(item.id)) ?? {};
          const previous = new Map(current.tools.map((tool) => [tool.name, tool.enabled]));
          // A failed test is recorded, so the card stops showing an earlier "connected".
          result = yield* discoverMcpTools(item, credentials).pipe(
            Effect.match({
              onFailure: (error): MarketplaceTestResult => ({
                health: "error",
                message: error.detail,
                accountLabel: null,
                tools: current.tools,
                checkedAt: nowIso(),
              }),
              onSuccess: (discovered): MarketplaceTestResult => ({
                health: "connected",
                message:
                  discovered.length === 0
                    ? "Connected, but the server reported no tools."
                    : item.mcp?.transport === "http"
                      ? `Connected. Seeded ${discovered.length} catalog tool${discovered.length === 1 ? "" : "s"}; live discovery over HTTP is not available yet.`
                      : `Connected. Discovered ${discovered.length} tool${discovered.length === 1 ? "" : "s"}.`,
                accountLabel: null,
                tools: discovered.map((tool) => ({
                  ...tool,
                  enabled:
                    previous.get(tool.name) ??
                    current.tools.find((entry) => entry.name === tool.name)?.enabled ??
                    true,
                })),
                checkedAt: nowIso(),
              }),
            }),
          );
        } else if (item.category === "skill") {
          const directory = yield* fsEffect(() => skillDirectory(item.id));
          const exists = yield* fsEffect(() =>
            pathExists(NodePath.join(directory, SKILL_FILE_NAME)),
          );
          result = {
            health: exists ? "ready" : "error",
            message: exists
              ? "Skill files are present in the app library."
              : "The skill folder is missing. Reinstall or update it.",
            accountLabel: null,
            tools: [],
            checkedAt: nowIso(),
          };
        } else {
          const exists = yield* fsEffect(() =>
            pathExists(NodePath.join(templatesDirectory, `${slugOf(item.id)}.json`)),
          );
          result = {
            health: exists ? "ready" : "error",
            message: exists
              ? "Agent template is installed."
              : "The agent template file is missing. Reinstall it.",
            accountLabel: null,
            tools: [],
            checkedAt: nowIso(),
          };
        }

        yield* saveUpdatedState(item.id, (stored) =>
          stored === undefined
            ? null
            : {
                ...stored,
                updatedAt: nowIso(),
                health: result.health,
                healthMessage: result.message,
                accountLabel: result.accountLabel,
                tools: result.tools,
                lastCheckedAt: result.checkedAt,
              },
        );
        return result;
      });

    const update: MarketplaceManager["Service"]["update"] = (itemId) =>
      Effect.gen(function* () {
        const item = findMarketplaceItem(itemId);
        const current = yield* readInstallation(itemId);
        if (item === undefined || current === undefined) {
          return yield* new MarketplaceError({ detail: "This resource is not installed." });
        }
        let health: StoredInstallation["health"] = current.health;
        let healthMessage = "Updated to the current catalog version.";
        if (!current.enabled) {
          // Rewriting files must not make a disabled resource look live again.
          health = "disabled";
          healthMessage = "Disabled in the marketplace.";
          if (item.category === "mcp") {
            const credentials = (yield* readSecret(item.id)) ?? {};
            yield* withLibraryWrite(() => writeMcpServer(item, credentials, false));
          } else if (item.category === "skill") {
            yield* withLibraryWrite(() => writeSkill(item, false));
          } else if (item.category === "agent-template") {
            yield* withLibraryWrite(() => writeTemplate(item));
          }
        } else if (item.category === "mcp") {
          const credentials = (yield* readSecret(item.id)) ?? {};
          yield* withLibraryWrite(() => writeMcpServer(item, credentials, true));
          const missing = (item.mcp?.requiredEnv ?? []).filter(
            (field) => field.required && credentials[field.key] === undefined,
          );
          if (missing.length > 0) {
            health = "needs-setup";
            healthMessage = `Missing ${missing.map((field) => field.label).join(", ")}.`;
          } else {
            health = current.health === "connected" ? "connected" : "ready";
          }
        } else if (item.category === "skill") {
          yield* withLibraryWrite(() => writeSkill(item, true));
          health = "ready";
        } else if (item.category === "agent-template") {
          yield* withLibraryWrite(() => writeTemplate(item));
          health = "ready";
        } else {
          const credentials = yield* readSecret(item.id);
          if (credentials?.token === undefined) {
            health = "needs-setup";
            healthMessage = "Add a credential to connect this integration.";
          } else {
            health = current.health === "connected" ? "connected" : "ready";
          }
        }
        return yield* saveUpdatedState(item.id, (stored) =>
          stored === undefined
            ? null
            : {
                ...stored,
                version: item.version,
                updatedAt: nowIso(),
                health,
                healthMessage,
              },
        );
      });

    const uninstall: MarketplaceManager["Service"]["uninstall"] = (itemId) =>
      Effect.gen(function* () {
        const item = findMarketplaceItem(itemId);
        if (item === undefined) {
          return yield* new MarketplaceError({ detail: "This marketplace item no longer exists." });
        }
        // Nothing to remove, and a same-named library entry is not Marketplace's to delete.
        if ((yield* readInstallation(item.id)) === undefined) return yield* list();
        if (item.category === "mcp") {
          yield* withLibraryWrite(() => removeMcpServer(item.id));
        } else if (item.category === "skill") {
          yield* withLibraryWrite(() => removeSkill(item));
        } else if (item.category === "agent-template") {
          yield* withLibraryWrite(() => removeTemplate(item.id));
        }
        // Every category may hold a credential; leaving one behind lets a reinstall without a
        // token keep testing as Connected against the old secret.
        yield* removeSecret(item.id);
        return yield* saveUpdatedState(item.id, () => null);
      });

    return {
      list,
      install,
      configure,
      assign,
      setEnabled,
      setTool,
      test,
      update,
      uninstall,
      streamChanges,
    } satisfies MarketplaceManager["Service"];
  });

export const layerWithOptions = (options: ManagerOptions = {}) =>
  Layer.effect(MarketplaceManager, make(options));

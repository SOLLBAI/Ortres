/** The rest of a home for a trial: settings that start nothing, secrets on request, no accounts. */
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import { Refusal } from "./folders.mjs";

/** Settings under which a server does nothing outside its home, and nothing to it by itself. */
const HELD_BACK = {
  providerInstances: {},
  textGenerators: {},
  inferenceServers: {},
  secretProviders: {},
  usageLimitSources: {},
  deviceHosts: [],
  easDeviceHosts: [],
  simlockDeviceHosts: [],
  simlockDeviceHostsEnabled: false,
  enableDeviceSupport: false,
  linkedEnvironmentsEnabled: false,
  guestSharingEnabled: false,
  workflowsEnabled: false,
  enablePreviewTunnel: false,
  enableAgentHistoryImport: false,
  enableProviderUpdateChecks: false,
  keepAwakeWhileAgentsWork: false,
  continueThreadsAfterServerUpdate: false,
  autoResumeLimitedThreads: false,
  snoozeLimitedThreads: false,
  compactIdleThreads: false,
  defaultAutoPull: false,
  projectAutoPullOverrides: {},
  automaticGitFetchInterval: 0,
  worktreeCleanup: { mode: "off" },
  storageCleanup: {},
  worktreesDirectory: "",
  previousWorktreesDirectories: [],
  addProjectBaseDirectory: "",
  defaultProjectScripts: [],
  projectScriptOverrides: {},
  sidebarAutoSettleAfterDays: null,
  sidebarAutoSettleOnMerge: false,
};
/** `providers` is how older versions kept what `providerInstances` holds now. */
const LEFT_OUT = ["providers", "idleCompaction", "cloudSpeechCredentials"];

/** `settings` as the trial uses them. The agents stay listed, each turned off. */
export function heldSettings(settings) {
  const isObject = (value) => value !== null && typeof value === "object" && !Array.isArray(value);
  if (!isObject(settings)) throw new Refusal("the settings of the source are not an object");
  const instances = isObject(settings.providerInstances) ? settings.providerInstances : {};
  const overrides = isObject(settings.projectSettingsOverrides)
    ? settings.projectSettingsOverrides
    : {};
  const isKept = ([key]) =>
    !Object.hasOwn(HELD_BACK, key) && !LEFT_OUT.includes(key) && key !== "providerInstances";
  return {
    ...Object.fromEntries(Object.entries(settings).filter(([key]) => !LEFT_OUT.includes(key))),
    ...HELD_BACK,
    // Only what tells the agents apart: their environment and options can hold keys and folders.
    providerInstances: Object.fromEntries(
      Object.entries(instances)
        .filter(([, instance]) => isObject(instance) && typeof instance.driver === "string")
        .map(([id, { driver }]) => [id, { driver, enabled: false }]),
    ),
    projectSettingsOverrides: Object.fromEntries(
      Object.entries(overrides)
        .filter(([, entry]) => isObject(entry))
        .map(([id, entry]) => [id, Object.fromEntries(Object.entries(entry).filter(isKept))]),
    ),
  };
}

/**
 * Never copied: what links this home with Ortres Connect, its relay and other environments, and the
 * keys by which others know the server.
 */
const NEVER = /^(?:cloud-|peer-link-|e2ee-identity)|signing-key|^session-/;

/** Copies the secrets that a trial may have. Answers how many, and how many stayed behind. */
function copySecrets(from, to) {
  const counts = { copied: 0, leftOut: 0 };
  if (!NodeFS.existsSync(from)) return counts;
  NodeFS.mkdirSync(to, { recursive: true, mode: 0o700 });
  for (const entry of NodeFS.readdirSync(from, { withFileTypes: true })) {
    if (!entry.isFile() || NEVER.test(entry.name)) {
      counts.leftOut += 1;
      continue;
    }
    NodeFS.copyFileSync(NodePath.join(from, entry.name), NodePath.join(to, entry.name));
    NodeFS.chmodSync(NodePath.join(to, entry.name), 0o600);
    counts.copied += 1;
  }
  return counts;
}

/** Makes `home` of a finished copy of the database and of the settings of `source`. */
export function fillHome({ source, home, database, withSecrets }) {
  const [from, to] = [source, home].map((base) => NodePath.join(base, "userdata"));
  NodeFS.mkdirSync(to, { recursive: true, mode: 0o700 });
  let settings = {};
  const file = NodePath.join(from, "settings.json");
  if (NodeFS.existsSync(file)) {
    try {
      settings = JSON.parse(NodeFS.readFileSync(file, "utf8"));
    } catch {
      // The message of the parser quotes the file.
      throw new Refusal("the settings of the source are not JSON");
    }
  }
  NodeFS.writeFileSync(
    NodePath.join(to, "settings.json"),
    `${JSON.stringify(heldSettings(settings), null, 2)}\n`,
    { mode: 0o600 },
  );
  const keybindings = NodePath.join(from, "keybindings.json");
  if (NodeFS.existsSync(keybindings)) {
    NodeFS.copyFileSync(keybindings, NodePath.join(to, "keybindings.json"));
  }
  NodeFS.copyFileSync(
    database,
    NodePath.join(to, "statev2.sqlite"),
    NodeFS.constants.COPYFILE_FICLONE,
  );
  return withSecrets
    ? copySecrets(NodePath.join(from, "secrets"), NodePath.join(to, "secrets"))
    : { copied: 0, leftOut: null };
}

/**
 * What a server of the trial finds around it: an empty home folder, so no signed-in program and no
 * key; no way to the network but this machine; and a git that reaches no remote.
 */
export function heldEnvironment(folder) {
  const home = NodePath.join(folder, "nobody");
  const roaming = NodePath.join(home, "AppData", "Roaming");
  const local = NodePath.join(home, "AppData", "Local");
  for (const path of [roaming, local]) NodeFS.mkdirSync(path, { recursive: true });
  const secret =
    /TOKEN|SECRET|PASSW|CREDENTIAL|API_?KEY|ACCESS_?KEY|SSH_|^XDG_|^(?:CLAUDE|CODEX|ANTHROPIC|OPENAI|AWS|GOOGLE|AZURE|GCM)_/i;
  const removed = Object.keys(process.env).filter((name) => secret.test(name));
  return {
    ...Object.fromEntries(removed.map((name) => [name, undefined])),
    HOME: home,
    USERPROFILE: home,
    HOMEDRIVE: undefined,
    HOMEPATH: undefined,
    APPDATA: roaming,
    LOCALAPPDATA: local,
    // Without it Node's fetch, and with it ortresd, goes past the closed proxy.
    NODE_USE_ENV_PROXY: "1",
    ALL_PROXY: "http://127.0.0.1:9",
    all_proxy: "http://127.0.0.1:9",
    GIT_ALLOW_PROTOCOL: "none",
    GIT_CONFIG_NOSYSTEM: "1",
    GIT_OPTIONAL_LOCKS: "0",
    GIT_TERMINAL_PROMPT: "0",
    ORTRES_DISABLE_AUTO_UPDATE: "1",
  };
}

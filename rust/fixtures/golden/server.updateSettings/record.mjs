// Records Node's raw `server.updateSettings` answers, with `settings.json` and the settings'
// secrets before and after each. Every secret in here is made up.
// Usage: node record.mjs --url http://127.0.0.1:PORT --state-dir BASE/userdata --token-file FILE
//   --out FILE
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";
import * as NodeUtil from "node:util";

const { values } = NodeUtil.parseArgs({
  options: {
    url: { type: "string" },
    "state-dir": { type: "string" },
    "token-file": { type: "string" },
    out: { type: "string" },
  },
});

const MARK = "\u2022\u2022\u2022\u2022\u2022\u2022";
const encode = (text) => Buffer.from(text, "utf8").toString("base64url");
const op = (reference) => ({ provider: "vault", reference });
const vault = { vault: { kind: "one_password", label: "Vault", config: { account: "fake" } } };
const FULL = ["settingsSecretReferences", "httpUsageLimitSources"];

/** `file` is `settings.json` beside `projectSettingsFolded`, or the exact text of it. */
const CASES = [
  {
    name: "sets plain values",
    patch: {
      addProjectBaseDirectory: "  ~/work ",
      defaultAutoPull: true,
      sidebarAutoSettleAfterDays: null,
    },
  },
  {
    name: "drops values that are the default again",
    file: {
      addProjectBaseDirectory: "~/work",
      defaultAutoPull: true,
      storageCleanup: { logsAfterDays: 7, worktreeOnMerge: true },
    },
    patch: {
      addProjectBaseDirectory: "",
      defaultAutoPull: false,
      storageCleanup: { logsAfterDays: null },
    },
  },
  {
    name: "an empty patch rewrites the file",
    text: '{\n  // kept by hand\n  "defaultAutoPull": true, "projectSettingsFolded": true, "responseStreamingMode": "token",\n}\n',
    patch: {},
  },
  {
    name: "writes in the order of the schema",
    file: {
      usageModelAliases: { b: "x" },
      favorites: [{ provider: "codex", model: "m" }],
      workflowsEnabled: true,
    },
    patch: { enableDeviceSupport: true, usageModelAliases: { a: "y", b: null, c: "z" } },
  },

  {
    name: "favorites and hidden models",
    file: {
      favorites: [{ provider: "codex", model: "a" }],
      providerModelPreferences: { codex: { hiddenModels: ["h"], modelOrder: ["o"] } },
    },
    patch: {
      setModelFavorites: [
        { provider: "codex", model: "b", favorite: true },
        { provider: "codex", model: "a", favorite: false },
        { provider: "codex", model: "b", favorite: true },
      ],
      setModelsHidden: [
        { provider: "codex", model: "x", hidden: true },
        { provider: "grok", model: "y", hidden: true },
        { provider: "codex", model: "h", hidden: false },
      ],
      setProviderModelOrder: { provider: "cursor", modelOrder: [" b ", "a"] },
    },
  },
  {
    name: "migrates preferences only while unset",
    file: { favorites: [] },
    patch: {
      migrateModelPreferences: {
        favorites: [{ provider: "codex", model: "old" }],
        providerModelPreferences: { codex: { hiddenModels: ["old"] } },
      },
    },
  },
  {
    name: "counts a model",
    file: {
      modelUsage: [
        { provider: "codex", model: "a", count: 2, lastUsedAt: 5 },
        { provider: "grok", model: "a", count: 1, lastUsedAt: 6 },
      ],
    },
    patch: { recordModelUsage: { provider: "codex", model: "a", lastUsedAt: 1790000000000 } },
  },
  {
    name: "counts a new model",
    patch: { recordModelUsage: { provider: "codex", model: "a", lastUsedAt: 1790000000000.5 } },
  },
  {
    name: "keeps the most used models of a harness",
    file: {
      modelUsage: [
        { provider: "grok", model: "g", count: 1, lastUsedAt: 1 },
        ...Array.from({ length: 25 }, (_, index) => ({
          provider: "codex",
          model: `m${index}`,
          count: index === 3 ? 1 : 2,
          lastUsedAt: index,
        })),
      ],
    },
    patch: { recordModelUsage: { provider: "codex", model: "new", lastUsedAt: 99 } },
  },
  {
    name: "resets the counts",
    file: { modelUsage: [{ provider: "codex", model: "a", count: 2, lastUsedAt: 5 }] },
    patch: { resetModelUsage: true },
  },

  {
    name: "a custom worktree cleanup starts from the storage rules",
    file: { storageCleanup: { worktreeOnMerge: true, worktreeAfterDays: 9 } },
    patch: { worktreeCleanup: { mode: "custom", rules: { worktreeOnDelete: true } } },
  },
  {
    name: "a custom worktree cleanup keeps its rules",
    file: {
      worktreeCleanup: {
        mode: "custom",
        rules: {
          worktreeAfterDays: 3,
          worktreeOnMerge: true,
          worktreeOnDelete: false,
          worktreeUnchanged: true,
        },
      },
    },
    patch: {
      worktreeCleanup: { mode: "custom", rules: { worktreeAfterDays: null } },
      storageCleanup: { worktreeAfterDays: 4 },
    },
  },
  {
    name: "remembers the worktrees directory it leaves",
    file: { worktreesDirectory: "/b", previousWorktreesDirectories: ["/a", "/c"] },
    patch: { worktreesDirectory: "/a" },
  },

  {
    name: "background intervals become a custom profile",
    patch: { automaticGitFetchInterval: 60000 },
  },
  {
    name: "background intervals of an older file",
    file: { automaticGitFetchInterval: 45000, backgroundActivityProfile: "performance" },
    patch: { providerHealthRefreshInterval: 60000 },
  },
  {
    name: "a background profile with an interval",
    patch: { backgroundActivityProfile: "battery-saver", providerHealthRefreshInterval: 1000.5 },
  },
  {
    name: "a background profile clears the overrides",
    file: {
      backgroundActivity: {
        profile: "custom",
        baseProfile: "performance",
        overrides: { pauseWhenOnBattery: true },
      },
    },
    patch: { backgroundActivityProfile: "performance" },
  },
  {
    name: "background activity outranks the older fields",
    file: {
      backgroundActivity: {
        profile: "custom",
        baseProfile: "performance",
        overrides: { pauseWhenOnBattery: true },
      },
    },
    patch: {
      backgroundActivity: { overrides: { hostPowerMonitorIdleInterval: 5000 } },
      automaticGitFetchInterval: 1,
    },
  },
  {
    name: "background overrides that match a profile",
    patch: {
      backgroundActivity: {
        profile: "custom",
        baseProfile: "balanced",
        overrides: {
          automaticGitFetchInterval: 15000,
          providerHealthRefreshInterval: 60000,
          hostPowerMonitorIdleInterval: 120000,
          pauseWhenHostLowPower: false,
          pauseWhenClientLowPower: false,
        },
      },
    },
  },

  { name: "the old compaction switch on", patch: { compactIdleThreads: true } },
  {
    name: "the old compaction switch off",
    file: { idleCompaction: "beforeCacheExpires" },
    patch: { compactIdleThreads: false },
  },
  {
    name: "the old compaction switch keeps never",
    file: { compactIdleThreads: "off" },
    patch: { compactIdleThreads: false },
  },
  { name: "a compaction mode", patch: { idleCompaction: "off", compactIdleThreads: true } },

  {
    name: "text generation options merge",
    file: {
      textGenerationModelSelection: {
        instanceId: "codex",
        model: "m",
        options: [
          { id: "a", value: "1" },
          { id: "b", value: true },
        ],
      },
    },
    patch: {
      textGenerationModelSelection: {
        options: [
          { id: "b", value: false },
          { id: "c", value: "x" },
        ],
      },
    },
  },
  {
    name: "text generation options clear",
    file: {
      textGenerationModelSelection: {
        instanceId: "codex",
        model: "m",
        options: [{ id: "a", value: "1" }],
      },
    },
    patch: { textGenerationModelSelection: { options: [] } },
  },
  {
    name: "text generation picks a model",
    patch: { textGenerationModelSelection: { model: "other" }, textGenerationFallback: "none" },
  },
  {
    name: "text generation goes back to automatic",
    file: { textGenerationModelSelection: { instanceId: "codex", model: "m" } },
    patch: {
      textGenerationModelSelection: {
        instanceId: "codex",
        model: "gpt-6-luna",
        options: [{ id: "reasoningEffort", value: "low" }],
      },
      textGenerationModelSelectionExplicit: false,
    },
  },
  {
    name: "other model selections are replaced",
    file: {
      defaultModelSelection: {
        instanceId: "codex",
        model: "m",
        options: [{ id: "a", value: "1" }],
      },
      reviewGuideModelSelection: { instanceId: "codex", model: "m" },
    },
    patch: {
      defaultModelSelection: { instanceId: "codex", model: "n" },
      reviewGuideModelSelection: null,
      sourceControlWriterModelSelection: {
        instanceId: "codex",
        model: "w",
        options: [{ id: "a", value: true }],
      },
      fallbackModelSelection: { instanceId: "grok", model: "f" },
      speechPostProcessingModelSelection: { instanceId: "grok", model: "s" },
    },
  },
  {
    name: "writing style and merge method",
    file: { sourceControlWritingStyle: { mode: "custom", customInstructions: "short" } },
    patch: {
      sourceControlWritingStyle: { followChangeRequestTemplates: false },
      pullRequestMergeMethod: "squash",
      environmentIcon: "laptop",
      defaultThreadEnvMode: "worktree",
      worktreeSubmodules: "none",
    },
  },
  {
    name: "nullable values go back",
    file: {
      pullRequestMergeMethod: "squash",
      environmentIcon: "laptop",
      defaultThreadEnvMode: "worktree",
      worktreeSubmodules: "none",
    },
    patch: {
      pullRequestMergeMethod: null,
      environmentIcon: null,
      defaultThreadEnvMode: null,
      worktreeSubmodules: null,
    },
  },
  {
    name: "lists are replaced",
    file: {
      hiddenThreadTags: ["a", "b"],
      snoozePresets: [{ kind: "after", minutes: 5 }],
      speechProjectCustomWords: [{ term: "A", aliases: [] }],
    },
    patch: {
      hiddenThreadTags: ["c"],
      snoozePresets: [],
      speechProjectCustomWords: [{ term: "Ortres", aliases: [] }],
      defaultProjectScripts: [
        { id: "a", name: "n", command: "c", icon: "play", runOnWorktreeCreate: true },
      ],
      sourceControlAuthorizedRepositories: { github: [" a/b "] },
      offeredSourceControlProviders: { github: true },
    },
  },
  {
    name: "a registry agent and a default model",
    file: {
      defaultModelSelection: { instanceId: "devReplay", model: "multi-turn" },
      providerInstances: {
        devReplay: {
          driver: "acpRegistry",
          displayName: "Replay (dev)",
          config: { source: "local", commandPath: "/fake/node", commandArgs: ["/fake/agent.ts"] },
        },
      },
    },
    patch: {
      addProjectBaseDirectory: "~/work",
      cloudSpeechCredentials: { openai: "fake-openai" },
    },
  },
  {
    name: "custom words with aliases",
    forwarded: true,
    patch: { speechProjectCustomWords: [{ term: "Ortres", aliases: ["or tress"] }] },
  },
  {
    name: "project overrides keep the keys of a newer client",
    patch: { projectSettingsOverrides: { p1: { later: { a: [1] }, defaultAutoPull: true } } },
  },
  {
    name: "usage prices and retention",
    file: {
      usagePriceOverrides: {
        a: { inputCostPerMillionTokens: 1, outputCostPerMillionTokens: 2 },
        b: { inputCostPerMillionTokens: 1, outputCostPerMillionTokens: 2 },
      },
    },
    patch: {
      usagePriceOverrides: {
        a: null,
        c: {
          inputCostPerMillionTokens: 0.25,
          outputCostPerMillionTokens: 1.5,
          cacheReadCostPerMillionTokens: 0,
        },
      },
      usageHistoryRetentionDays: "unlimited",
    },
  },

  {
    name: "project overrides replace an entry",
    file: {
      projectSettingsOverrides: {
        p1: {
          defaultAutoPull: true,
          branchNamePrefix: "x",
          providerInstances: { codex: { enabled: false } },
          later: { a: 1 },
        },
        p2: { defaultAutoPull: true },
      },
    },
    patch: {
      projectSettingsOverrides: {
        p1: {
          responseStreamingMode: "turn",
          sourceControlWritingStyle: {
            mode: "custom",
            customInstructions: "s",
            followChangeRequestTemplates: true,
          },
        },
        p2: null,
        p3: {},
      },
    },
  },
  {
    name: "older project maps",
    file: {
      projectSettingsOverrides: {
        p1: { defaultAutoPull: true },
        p2: { enableAgentBrowserAccess: false },
      },
      projectAutoPullOverrides: { p1: true },
      projectAgentBrowserAccessOverrides: { p2: false },
    },
    patch: {
      projectAutoPullOverrides: { p1: null, p3: false },
      projectAgentBrowserAccessOverrides: { p1: true },
      projectScriptOverrides: {
        p2: [{ id: "a", name: "n", command: "c", icon: "play", runOnWorktreeCreate: false }],
        p4: null,
      },
    },
  },

  {
    name: "stores a new secret",
    patch: { cloudSpeechCredentials: { openai: " fake-openai ", xai: "" } },
  },
  {
    name: "keeps a secret shown as saved",
    secrets: { "voice-cloud-openai": "fake-openai" },
    file: { cloudSpeechCredentials: { openai: MARK } },
    patch: { cloudSpeechCredentials: { openai: MARK, xai: "fake-xai" } },
  },
  {
    name: "replaces and clears secrets",
    secrets: { "voice-cloud-openai": "fake-openai", "voice-cloud-xai": "fake-xai" },
    file: { cloudSpeechCredentials: { openai: MARK, xai: MARK } },
    patch: { cloudSpeechCredentials: { openai: "fake-new", xai: "" } },
  },
  {
    name: "a saved mark without a secret",
    file: { cloudSpeechCredentials: { openai: MARK } },
    patch: { defaultAutoPull: true },
  },
  {
    name: "an older client sends a reference back as saved",
    capabilities: [],
    file: {
      secretProviders: vault,
      cloudSpeechCredentials: { openai: op("op://Fake/a/b") },
      usageLimitSources: { m: { kind: "http", url: "u", managementKey: op("op://Fake/a/c") } },
    },
    patch: {
      cloudSpeechCredentials: { openai: MARK },
      usageLimitSources: {
        p: { kind: "cliproxy", url: "http://127.0.0.1:1", managementKey: "fake-key" },
      },
    },
  },
  {
    name: "a reference replaces a stored secret",
    secrets: { "voice-cloud-openai": "fake-openai" },
    file: { secretProviders: vault, cloudSpeechCredentials: { openai: MARK } },
    patch: { cloudSpeechCredentials: { openai: op(" op://Fake/a/b ") } },
  },
  {
    name: "removing a secret provider clears its references",
    file: {
      secretProviders: { ...vault, other: { ...vault.vault, label: "Other" } },
      cloudSpeechCredentials: {
        openai: op("op://Fake/a/b"),
        xai: { provider: "other", reference: "op://Fake/a/b" },
      },
      providerInstances: {
        codex: {
          driver: "codex",
          enabled: false,
          environment: [
            { name: "A", value: "", sensitive: true, secret: op("op://Fake/a/b") },
            { name: "B", value: "plain", sensitive: false },
          ],
        },
      },
    },
    patch: { secretProviders: { vault: null } },
  },
  {
    name: "adds a secret provider",
    patch: {
      secretProviders: {
        work: { kind: "one_password", label: " Work ", config: { account: "fake.1password.com" } },
      },
    },
  },

  {
    name: "provider instances are replaced",
    secrets: {
      [`provider-env-${encode("codex")}-${encode("KEY")}`]: "fake-key",
      [`provider-env-${encode("old")}-${encode("KEY")}`]: "fake-old",
    },
    file: {
      providerInstances: {
        codex: {
          driver: "codex",
          enabled: false,
          environment: [{ name: "KEY", value: "", sensitive: true, valueRedacted: true }],
        },
        old: {
          driver: "codex",
          enabled: false,
          environment: [{ name: "KEY", value: "", sensitive: true, valueRedacted: true }],
        },
      },
    },
    patch: {
      providerInstances: {
        codex: {
          driver: "codex",
          config: { enabled: false, binaryPath: "codex" },
          environment: [
            { name: "KEY", value: "", sensitive: true, valueRedacted: true },
            { name: "NEW", value: "fake-new", sensitive: true },
            { name: "PLAIN", value: " v ", sensitive: false },
          ],
        },
      },
    },
  },
  {
    name: "a variable stops being sensitive",
    secrets: { [`provider-env-${encode("codex")}-${encode("KEY")}`]: "fake-key" },
    file: {
      providerInstances: {
        codex: {
          driver: "codex",
          enabled: false,
          environment: [{ name: "KEY", value: "", sensitive: true, valueRedacted: true }],
        },
      },
    },
    patch: {
      providerInstances: {
        codex: {
          driver: "codex",
          enabled: false,
          environment: [{ name: "KEY", value: "plain", sensitive: false }],
        },
      },
    },
  },
  {
    name: "a duplicate variable does not remove the secret of the other",
    secrets: { [`provider-env-${encode("codex")}-${encode("KEY")}`]: "fake-key" },
    file: {
      providerInstances: {
        codex: {
          driver: "codex",
          enabled: false,
          environment: [{ name: "KEY", value: "", sensitive: true, valueRedacted: true }],
        },
      },
    },
    patch: {
      providerInstances: {
        codex: {
          driver: "codex",
          enabled: false,
          environment: [
            { name: "KEY", value: "plain", sensitive: false },
            { name: "KEY", value: "", sensitive: true, valueRedacted: true },
          ],
        },
      },
    },
  },
  {
    name: "an inline variable moves to the store",
    file: {
      providerInstances: {
        codex: {
          driver: "codex",
          enabled: false,
          environment: [{ name: "KEY", value: "fake-inline", sensitive: true }],
        },
      },
    },
    patch: {
      providerInstances: {
        codex: {
          driver: "codex",
          enabled: false,
          environment: [{ name: "KEY", value: "", sensitive: true, valueRedacted: true }],
        },
      },
    },
  },
  {
    name: "creates an instance with a secret in its config",
    mutation: {
      operation: "create",
      instanceId: "gem",
      instance: {
        driver: "antigravity",
        enabled: false,
        displayName: " Gem ",
        config: { apiKey: "fake-gem" },
      },
    },
    patch: {},
  },
  {
    name: "saves an instance beside a patch",
    secrets: {
      [`provider-config-${encode("oc")}-${encode("opencode")}-${encode("serverPassword")}`]:
        "fake-password",
    },
    file: {
      providerInstances: {
        oc: { driver: "opencode", enabled: false, config: { serverPassword: MARK } },
        codex: { driver: "codex", enabled: false },
      },
    },
    mutation: {
      operation: "upsert",
      instanceId: "oc",
      instance: {
        driver: "opencode",
        enabled: false,
        config: { serverUrl: "http://127.0.0.1:1", serverPassword: MARK },
      },
    },
    patch: { defaultAutoPull: true },
  },
  {
    name: "removes an instance and its secret",
    secrets: {
      [`provider-config-${encode("oc")}-${encode("opencode")}-${encode("serverPassword")}`]:
        "fake-password",
    },
    file: {
      providerInstances: {
        oc: { driver: "opencode", enabled: false, config: { serverPassword: MARK } },
        codex: { driver: "codex", enabled: false },
      },
    },
    mutation: { operation: "remove", instanceId: "oc" },
    patch: {},
  },

  {
    name: "source control tokens merge by host",
    secrets: {
      [`source-control-${encode("github")}-${encode("tokens")}-${encode("github.com")}`]:
        "fake-hub",
    },
    file: { sourceControlHosts: { github: { tokens: { "github.com": MARK } } } },
    patch: {
      sourceControlHosts: {
        github: { tokens: { " GHE.example ": "fake-ghe" } },
        gitcafe: { token: "fake-cafe" },
      },
    },
  },
  {
    name: "no source control tokens clear them all",
    secrets: {
      [`source-control-${encode("github")}-${encode("tokens")}-${encode("github.com")}`]:
        "fake-hub",
    },
    file: { sourceControlHosts: { github: { tokens: { "github.com": MARK } } } },
    patch: { sourceControlHosts: { github: { tokens: {} } } },
  },
  {
    name: "inference servers and generators merge",
    secrets: {
      [`inference-server-${encode("a")}-${encode("apiKey")}`]: "fake-a",
      [`text-generator-${encode("g")}-${encode("apiKey")}`]: "fake-g",
    },
    file: {
      inferenceServers: { a: { baseUrl: "http://127.0.0.1:1", apiKey: MARK, enabled: false } },
      textGenerators: {
        g: { kind: "anthropic", baseUrl: "https://fake.example", apiKey: MARK, enabled: false },
      },
    },
    patch: {
      inferenceServers: {
        a: { baseUrl: "http://127.0.0.1:2", apiKey: MARK, enabled: false },
        b: { baseUrl: "http://127.0.0.1:3", apiKey: "fake-b", enabled: false, maxConcurrency: 2 },
      },
      textGenerators: { g: null },
    },
  },
  {
    name: "a simlock token stays with its gateway",
    secrets: {
      [`simlock-device-host-${encode("s")}-${encode("agentToken")}`]: "fake-s",
      [`simlock-device-host-${encode("t")}-${encode("agentToken")}`]: "fake-t",
    },
    file: {
      simlockDeviceHosts: [
        { kind: "simlock", id: "s", label: "S", gatewayUrl: "https://a.example", agentToken: MARK },
        { kind: "simlock", id: "t", label: "T", gatewayUrl: "https://a.example", agentToken: MARK },
      ],
    },
    patch: {
      deviceHosts: [],
      simlockDeviceHosts: [
        { kind: "simlock", id: "s", label: "S", gatewayUrl: "https://b.example", agentToken: MARK },
        {
          kind: "simlock",
          id: "t",
          label: "T2",
          gatewayUrl: "https://A.example:443/",
          agentToken: MARK,
        },
      ],
      easDeviceHosts: [{ kind: "eas", id: "e", label: "E", accessToken: "fake-e" }],
    },
  },

  {
    name: "providers need their own scope",
    scopes: ["settings:write"],
    patch: { defaultAutoPull: true, inferenceServers: {} },
  },
  {
    name: "a reference needs the scope of providers",
    scopes: ["settings:write"],
    patch: { cloudSpeechCredentials: { openai: op("op://Fake/a/b") } },
  },
  {
    name: "access settings need their own scope",
    scopes: ["settings:write", "providers:manage"],
    patch: { enablePreviewTunnel: false },
  },
  {
    name: "scripts need the scope of operating",
    scopes: ["settings:write"],
    patch: { projectSettingsOverrides: { p1: { defaultProjectScripts: [] } } },
  },
  {
    name: "removing a secret provider needs both",
    scopes: ["providers:manage"],
    patch: { secretProviders: { vault: null } },
  },
  {
    name: "an instance alone needs only the scope of providers",
    scopes: ["settings:write"],
    patch: {},
    mutation: { operation: "remove", instanceId: "x" },
  },
  {
    name: "an instance beside a patch needs both",
    scopes: ["providers:manage"],
    patch: { defaultAutoPull: true },
    mutation: { operation: "remove", instanceId: "x" },
  },
  { name: "the scope is enough", scopes: ["settings:write"], patch: { defaultAutoPull: true } },
];

const SETTINGS_SECRET =
  /^(provider-config|provider-env|source-control|usage-limit-source|inference-server|text-generator|device-host|simlock-device-host|voice-cloud)-/;
const token = NodeFS.readFileSync(values["token-file"], "utf8").trim();
const origin = new URL(values.url);
const settingsPath = NodePath.join(values["state-dir"], "settings.json");
const secretsDir = NodePath.join(values["state-dir"], "secrets");
const headers = (bearer) => ({ authorization: `Bearer ${bearer}` });

async function post(path, bearer, body) {
  const response = await fetch(`${origin.origin}${path}`, {
    method: "POST",
    headers: { ...headers(bearer), "content-type": "application/json" },
    ...(body === undefined ? {} : { body: JSON.stringify(body) }),
  });
  if (!response.ok) throw new Error(`${path}: ${response.status}`);
  return response.json();
}

async function connect(bearer, capabilities) {
  const { ticket } = await post("/api/auth/websocket-ticket/rpc", bearer);
  const url = new URL(origin.origin);
  url.protocol = "ws:";
  url.pathname = "/ws";
  url.search = `?orchestrationProtocol=2&wsTicket=${encodeURIComponent(ticket)}&clientCapabilities=${capabilities.join(",")}`;
  const socket = new WebSocket(url);
  await new Promise((resolve, reject) => {
    socket.addEventListener("open", resolve, { once: true });
    socket.addEventListener("error", reject, { once: true });
  });
  return socket;
}

function request(socket, payload) {
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error("timeout")), 30_000);
    socket.addEventListener("message", (event) => {
      for (const line of String(event.data).split("\n")) {
        if (line.length === 0) continue;
        const message = JSON.parse(line);
        if (message._tag === "Ping") socket.send(JSON.stringify({ _tag: "Pong" }));
        if (message._tag === "Exit" && message.requestId === "1") {
          clearTimeout(timer);
          resolve(message.exit);
        }
      }
    });
    socket.send(
      JSON.stringify({
        _tag: "Request",
        id: "1",
        tag: "server.updateSettings",
        payload,
        headers: [],
      }),
    );
  });
}

const secretNames = () =>
  NodeFS.readdirSync(secretsDir)
    .filter((name) => name.endsWith(".bin") && SETTINGS_SECRET.test(name))
    .map((name) => name.slice(0, -4))
    .sort();
const secretPath = (name) => NodePath.join(secretsDir, `${name}.bin`);

const tokens = new Map([[undefined, token]]);
if (process.env.SCOPED_TOKENS) {
  for (const [scopes, scoped] of Object.entries(JSON.parse(process.env.SCOPED_TOKENS))) {
    tokens.set(scopes, scoped);
  }
}

const lines = [];
for (const entry of CASES) {
  const before =
    entry.text ?? `${JSON.stringify({ projectSettingsFolded: true, ...entry.file }, null, 2)}\n`;
  const secrets = entry.secrets ?? {};
  const capabilities = entry.capabilities ?? FULL;
  const payload = {
    patch: entry.patch,
    ...(entry.mutation === undefined ? {} : { providerInstanceMutation: entry.mutation }),
  };
  const bearer = tokens.get(entry.scopes?.join(" "));
  if (bearer === undefined) throw new Error(`no token for ${entry.scopes}`);
  const socket = await connect(bearer, capabilities);
  for (const name of secretNames()) NodeFS.rmSync(secretPath(name));
  for (const [name, value] of Object.entries(secrets))
    NodeFS.writeFileSync(secretPath(name), value);
  NodeFS.writeFileSync(settingsPath, before);
  const exit = await request(socket, payload);
  socket.close();
  lines.push(
    JSON.stringify({
      name: entry.name,
      ...(entry.scopes === undefined ? {} : { scopes: entry.scopes }),
      ...(entry.forwarded ? { forwarded: true } : {}),
      client: {
        secretReferences: capabilities.includes("settingsSecretReferences"),
        httpUsageLimitSources: capabilities.includes("httpUsageLimitSources"),
      },
      before: { file: before, secrets },
      payload,
      exit,
      after: {
        file: NodeFS.readFileSync(settingsPath, "utf8"),
        secrets: Object.fromEntries(
          secretNames().map((name) => [name, NodeFS.readFileSync(secretPath(name), "utf8")]),
        ),
      },
    }),
  );
}
NodeFS.writeFileSync(values.out, `${lines.join("\n")}\n`);
console.log(`recorded ${lines.length} answers`);

import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import { createProject, launchThread, makeIds } from "./flows.mjs";
import { createPathMask, makeGitRepository, sleep } from "./harness.mjs";
import {
  AGENT,
  call,
  door,
  holderProvider,
  mintClient,
  noteNodeCalls,
} from "./mcp-endpoint-flow.mjs";
import { wordedHere } from "./mcp-protocol-flow.mjs";

const THEME = { name: "Scenario Set", appearance: "dark", canvas: "#101010", accent: "#7aa2f7" };

/** Marks a call that ortresd leaves to Node, which words the answer. */
const NODE = { node: true };

/** The time a choice was made at, by which clients tell two choices of one theme apart. */
const withoutTimes = ({ defaultThemeSetAt, defaultAppearanceSetAt, ...settings }) => ({
  ...settings,
  themeSet: Boolean(defaultThemeSetAt),
  appearanceSet: Boolean(defaultAppearanceSetAt),
});

/** The environment, theme and device tools over the server's `/mcp`. No device host is started. */
export const mcpEnvironmentToolsFlow = {
  name: "mcp-environment-tools",
  threads: true,
  async run({ startPeer, repoRoot }, record) {
    const ids = makeIds();
    let step = 200;
    const nextId = () =>
      ids.projectId.replace(/[0-9a-f]{12}$/, (step++).toString(16).padStart(12, "0"));
    let files;
    let noted;
    const server = await startPeer({
      prepare(folder) {
        files = {
          door: NodePath.join(folder, "door.json"),
          release: NodePath.join(folder, "release"),
        };
        noted = NodePath.join(folder, "mcp-calls.txt");
        NodeFS.writeFileSync(noted, "");
        return {
          env: noteNodeCalls(noted),
          settings: {
            projectSettingsFolded: true,
            defaultModelSelection: AGENT,
            providerInstances: { [AGENT.instanceId]: holderProvider(repoRoot, files) },
          },
        };
      },
    });
    const misplaced = [];
    try {
      // Whether ortresd runs the threads, and with them the tools.
      const takenOver =
        !["node", "without-node"].includes(server.backend) &&
        NodeFS.existsSync(
          NodePath.join(server.home, "userdata", "orchestration-backups", "current.json"),
        );
      const workspace = makeGitRepository(NodePath.join(server.tmp, "workspace-environment"));
      await createProject(server.client, ids, workspace, "MCP environment");
      await launchThread(server.client, {
        commandId: nextId(),
        threadId: nextId(),
        projectId: ids.projectId,
        title: "MCP environment",
        modelSelection: AGENT,
        initialMessage: { messageId: nextId(), text: "Hold the turn", attachments: [] },
      });
      const deadline = Date.now() + 60_000;
      while (!NodeFS.existsSync(files.door)) {
        if (Date.now() > deadline) throw new Error("The agent did not start");
        await sleep(50);
      }
      const { url, authorization } = JSON.parse(NodeFS.readFileSync(files.door, "utf8"));
      const mask = createPathMask([["TMP", server.tmp]]);
      const sessionOf = async (at, credential) => {
        const session = await door({ url: at, mask }, credential).open();
        let id = 0;
        return async (step, name, args, { node = false } = {}) => {
          const { status, headers, body } = await session.post(call(++id, name, args));
          record(step, { status, type: headers["content-type"], body });
          const reached = NodeFS.readFileSync(noted, "utf8").includes(`${session.id} ${id} `);
          if (takenOver && reached !== (node && !wordedHere(body))) {
            misplaced.push(`${step}: answered by ${reached ? "Node" : "ortresd"}`);
          }
        };
      };
      const settingsFile = NodePath.join(server.home, "userdata", "settings.json");
      const stored = (...keys) => {
        const settings = JSON.parse(NodeFS.readFileSync(settingsFile, "utf8"));
        return Object.fromEntries(keys.map((key) => [key, settings[key]]));
      };
      const tool = await sessionOf(url, authorization);

      const READ = "t3_environment_read";
      const UPDATE = "t3_environment_preferences_update";
      await tool("environment.read", READ, {});
      await tool("environment.read.undeclared", READ, { extra: true }, NODE);
      await tool("environment.read.elsewhere", READ, { environmentId: "nowhere" }, NODE);
      await tool("environment.update", UPDATE, {
        defaultThreadEnvMode: "worktree",
        enableProviderUpdateChecks: false,
        backgroundActivity: { profile: "battery-saver" },
        sourceControlWritingStyle: { mode: "custom", customInstructions: "  Be brief.  " },
      });
      record(
        "environment.update.stored",
        stored(
          "defaultThreadEnvMode",
          "enableProviderUpdateChecks",
          "backgroundActivity",
          "sourceControlWritingStyle",
        ),
      );
      await tool("environment.update.clears", UPDATE, {
        defaultThreadEnvMode: null,
        sourceControlWritingStyle: { customInstructions: "" },
      });
      await tool("environment.update.nothing", UPDATE, {});
      const custom = { backgroundActivity: { profile: "custom" } };
      await tool("environment.update.badProfile", UPDATE, custom, NODE);
      await tool("environment.read.after", READ, {});

      const SET = "t3_theme_set";
      await tool("theme.set.publish", SET, { themeId: "scenario-set", theme: THEME });
      const file = NodePath.join(server.home, "userdata", "themes", "scenario-set.json");
      record("theme.set.publish.file", JSON.parse(NodeFS.readFileSync(file, "utf8")));
      await tool("theme.set.appearance", SET, { appearance: "light" });
      const chosen = [
        "defaultTheme",
        "defaultThemeSetAt",
        "defaultAppearance",
        "defaultAppearanceSetAt",
      ];
      record("theme.set.stored", withoutTimes(stored(...chosen)));
      await tool("theme.set.unknown", SET, { themeId: "not-there" });
      await tool("theme.set.nothing", SET, {});
      await tool("theme.set.noId", SET, { theme: THEME }, NODE);
      const unreadable = { themeId: "mine", theme: { ...THEME, canvas: "red" } };
      await tool("theme.set.unreadable", SET, unreadable, NODE);

      // Device access is off, which each says. Node words the failure of the one that answers an image.
      await tool("device.list", "device_list", {});
      await tool("device.open", "device_open", { platform: "ios" });
      await tool("device.screenshot", "device_screenshot", {}, NODE);
      await tool("device.close", "device_close", {});

      for (const access of ["full-access", "read-only"]) {
        const credential = await mintClient(repoRoot, server, access);
        const outside = await sessionOf(new URL("/mcp", server.origin).href, credential);
        await outside(`outside.${access}.read`, READ, {});
        const patch = { newWorktreesStartFromOrigin: false };
        await outside(`outside.${access}.update`, UPDATE, patch);
        await outside(`outside.${access}.theme`, SET, { appearance: "dark" });
      }
      if (misplaced.length > 0) throw new Error(`Misplaced calls: ${misplaced.join("; ")}`);
    } finally {
      NodeFS.writeFileSync(files.release, "");
      await server.stop();
    }
  },
};

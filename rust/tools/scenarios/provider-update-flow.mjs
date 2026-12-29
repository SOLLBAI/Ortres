import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import { INSTANCE, isolate, MODEL } from "./claude-flow.mjs";
import { sleep } from "./harness.mjs";

const UPDATE = "server.updateProvider";
const CLAUDE = { provider: "claudeAgent", instanceId: INSTANCE };

/** What an answer says of the updated provider, without the times of this run. */
function outcome(exit) {
  if (exit._tag !== "Success") return exit;
  const provider = exit.value.providers.find(({ instanceId }) => instanceId === INSTANCE);
  const { startedAt, finishedAt, ...state } = provider.updateState;
  return {
    providers: exit.value.providers.map(({ instanceId }) => instanceId).toSorted(),
    version: provider.version,
    status: provider.status,
    timed: startedAt <= finishedAt,
    state,
  };
}

/** One-click updates of a provider, whose program is the scenario's own Claude. */
export const providerUpdateFlow = {
  name: "provider-update",
  async run({ startPeer, repoRoot }, record) {
    let claude;
    const server = await startPeer({
      prepare(folder) {
        // Where Claude's own installer keeps its versions, so that `claude update` applies.
        claude = isolate(folder, repoRoot, "versions/2.1.300");
        const { env, providerInstances } = claude;
        const settings = { defaultModelSelection: MODEL, providerInstances };
        return { env, settings: { projectSettingsFolded: true, ...settings } };
      },
    });
    const { client } = server;
    const update = (payload) => client.request(UPDATE, payload);
    const file = (name) => NodePath.join(claude.root, name);
    const running = async () => {
      const deadline = Date.now() + 90_000;
      while (!NodeFS.existsSync(file("updating"))) {
        if (Date.now() > deadline) throw new Error("The update command did not start");
        await sleep(50);
      }
      NodeFS.rmSync(file("updating"));
    };
    const end = (verdict) => NodeFS.writeFileSync(file("update-ends"), verdict);
    try {
      record("an unknown instance", await update({ ...CLAUDE, instanceId: "claude_gone" }));
      record("a provider of another driver", await update({ ...CLAUDE, provider: "codex" }));
      record("a version nobody recommends", outcome(await update({ ...CLAUDE, targetVersion: "1.0.0" })));

      const failing = update(CLAUDE);
      await running();
      record("a second update", await update(CLAUDE));
      end("failed");
      record("the installer fails", outcome(await failing));

      NodeFS.rmSync(file("update-ends"));
      const updating = update(CLAUDE);
      await running();
      end("updated");
      record("the installer succeeds", outcome(await updating));
      claude.check();
    } finally {
      // An installer that still waits would outlive the server.
      end("failed");
      await server.stop();
    }
  },
};

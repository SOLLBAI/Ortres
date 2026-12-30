/** Registers `Replay (dev)`, a free ACP agent that plays recorded turns, on a dev server's home. */

import * as HostProcess from "@ortres/shared/HostProcess";
import { fromJsonStringPretty } from "@ortres/shared/schemaJson";
import * as Effect from "effect/Effect";
import * as FileSystem from "effect/FileSystem";
import * as Path from "effect/Path";
import * as Schema from "effect/Schema";

export const REPLAY_INSTANCE_ID = "devReplay";

const Json = fromJsonStringPretty(Schema.Record(Schema.String, Schema.Unknown));
const decodeSettings = Schema.decodeEffect(Json);
const encodeSettings = Schema.encodeEffect(Json);

const fields = (value: unknown): Record<string, unknown> =>
  typeof value === "object" && value !== null && !Array.isArray(value) ? { ...value } : {};

/** Best effort, before the server starts. Keeps user edits, such as turning the provider off. */
export const seedReplayProvider = Effect.fn("seedReplayProvider")(function* (home: string) {
  const fs = yield* FileSystem.FileSystem;
  const path = yield* Path.Path;
  const file = path.join(home, "userdata/settings.json");
  const agent = path.join(path.dirname(import.meta.dirname), "dev-replay-agent.ts");
  const node = yield* HostProcess.ExecutablePath;
  yield* Effect.gen(function* () {
    const text = (yield* fs.exists(file)) ? yield* fs.readFileString(file) : "{}";
    const settings = yield* decodeSettings(text);
    const instances = fields(settings.providerInstances);
    const existing = fields(instances[REPLAY_INSTANCE_ID]);
    const config = fields(existing.config);
    // Rewritten only when stale: the node and checkout paths can move.
    const args = config.commandArgs;
    if (config.commandPath === node && Array.isArray(args) && args[0] === agent) return;
    instances[REPLAY_INSTANCE_ID] = {
      displayName: "Replay (dev)",
      ...existing,
      driver: "acpRegistry",
      config: { ...config, source: "local", commandPath: node, commandArgs: [agent] },
    };
    yield* fs.makeDirectory(path.dirname(file), { recursive: true });
    yield* fs.writeFileString(
      file,
      yield* encodeSettings({ ...settings, providerInstances: instances }),
    );
  }).pipe(
    Effect.catch((cause) =>
      Effect.logWarning(`[dev-runner] could not register the replay provider in ${file}`, cause),
    ),
    Effect.asVoid,
  );
});

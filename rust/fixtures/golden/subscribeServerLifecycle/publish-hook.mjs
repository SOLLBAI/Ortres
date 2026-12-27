// Preloaded into the Node server by `record.mjs`: publishes each event written to `<dir>/<n>.json`
// through the server's own `ServerLifecycleEvents`.
import * as NodeFS from "node:fs";
import * as NodeModule from "node:module";
import * as NodePath from "node:path";

const layer = "Layer.effect(ServerLifecycleEvents, make());";

NodeModule.registerHooks({
  load(url, context, nextLoad) {
    const loaded = nextLoad(url, context);
    if (!url.endsWith("/apps/server/src/serverLifecycleEvents.ts")) return loaded;
    const source = String(loaded.source);
    if (!source.includes(layer))
      throw new Error("serverLifecycleEvents.ts changed: update this hook");
    const tapped =
      "Layer.effect(ServerLifecycleEvents, Effect.tap(make(), (service) => Effect.sync(() => globalThis.recordLifecycle(service, Effect))));";
    return { ...loaded, source: source.replace(layer, tapped) };
  },
});

globalThis.recordLifecycle = (service, Effect) => {
  let next = 1;
  setInterval(() => {
    const file = NodePath.join(process.env.RECORD_LIFECYCLE_DIR, `${next}.json`);
    if (!NodeFS.existsSync(file)) return;
    next++;
    Effect.runFork(service.publish(JSON.parse(NodeFS.readFileSync(file, "utf8"))));
  }, 50).unref();
};

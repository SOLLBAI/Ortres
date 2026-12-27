// Records `subscribeServerLifecycle` from a running Node server; README.md says how to run it.
import * as NodeFS from "node:fs";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";
import * as NodeURL from "node:url";

import { sleep, startBackend } from "../../../tools/scenarios/harness.mjs";

const here = import.meta.dirname;
const dir = NodeFS.mkdtempSync(NodePath.join(NodeOS.tmpdir(), "ortres-lifecycle-"));
process.env.RECORD_LIFECYCLE_DIR = dir;
process.env.NODE_OPTIONS = `--import=${NodeURL.pathToFileURL(NodePath.join(here, "publish-hook.mjs"))}`;

const backend = await startBackend({
  backend: "node",
  repoRoot: NodePath.resolve(here, "../../../.."),
});
try {
  const { client } = backend;
  // What the server itself published names this machine; ortresd passes payloads on unread.
  const redact = (event) =>
    event.payload.environment === undefined ? event : { ...event, payload: { cwd: "<server>" } };
  const subscribe = () => {
    const chunks = [];
    const { id } = client.stream("subscribeServerLifecycle", {}, () => {});
    client.ws.addEventListener("message", ({ data }) => {
      const message = JSON.parse(data);
      if (message._tag === "Chunk" && message.requestId === id)
        chunks.push(message.values.map(redact));
    });
    return chunks;
  };
  const migration = (payload) => ({ version: 1, type: "legacyThreadMigration", payload });
  let welcome;
  client.stream("subscribeServerLifecycle", {}, (event) => {
    if (event.type === "welcome") welcome ??= event;
  });
  const early = subscribe();
  await sleep(500);
  const published = [
    migration({ status: "running", totalThreadCount: 2 }),
    { version: 1, type: "welcome", payload: welcome.payload },
    migration({ status: "complete", totalThreadCount: 2 }),
  ];
  for (const [index, event] of published.entries()) {
    NodeFS.writeFileSync(NodePath.join(dir, "next"), JSON.stringify(event));
    NodeFS.renameSync(NodePath.join(dir, "next"), NodePath.join(dir, `${index + 1}.json`));
    await sleep(300);
  }
  const late = subscribe();
  await sleep(500);
  NodeFS.writeFileSync(
    NodePath.join(here, "node.json"),
    `${JSON.stringify({ published: published.map(redact), early, late }, null, 2)}\n`,
  );
  if (late.length === 0) throw new Error(backend.logs());
} finally {
  await backend.stop();
  NodeFS.rmSync(dir, { recursive: true, force: true });
}

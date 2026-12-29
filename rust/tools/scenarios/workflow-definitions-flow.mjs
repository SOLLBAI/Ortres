/**
 * The definition files of workflows: what `workflows.saveDefinition`, `getDefinition`,
 * `deleteDefinition`, `subscribe` and `counts` answer. A file is TypeScript, so Node loads it
 * whoever serves these; the four loading cases of `WorkflowRuntime.test.ts` are asked here over
 * that boundary.
 */
import { unwrapExit } from "./harness.mjs";
import { expect, expectEqual } from "./thread-flows.mjs";

/** A file that is given up on takes Node 20 seconds. */
const WAIT_MS = 90_000;

const workflow = (name, version = 1) =>
  `T3.workflow("${name}", { version: ${version}, payload: Schema.Struct({}) }, () => Effect.void);\n`;

const sorter = (asks) => `const { workflow, ask } = T3;
workflow("sorter", { version: 1, payload: Schema.Struct({})${asks} }, () =>
  ask("sort", { kind: "feture", title: "Which way?", choices: ["Yes", "No"] }),
);
`;

/** Its top level waits until the file after it lets it go, and registers only then. */
const SLOW = `await new Promise((resolve) => { globalThis.t3ScenarioResume = resolve; });
${workflow("slow")}`;

/** Goes on loading until the top level of the first one has run to its end. */
const NEXT = `${workflow("next")}globalThis.t3ScenarioResume?.();
await new Promise((resolve) => setImmediate(resolve));
`;

/** The latest value of a stream, and a wait for the value that holds. */
function follow(client, tag) {
  let latest;
  let notify = () => {};
  const subscription = client.stream(tag, {}, (value) => {
    latest = value;
    notify();
  });
  const until = (what, holds) =>
    new Promise((resolve, reject) => {
      const timeout = setTimeout(() => {
        reject(new Error(`Timed out waiting for ${what}: ${JSON.stringify(latest)}`));
      }, WAIT_MS);
      notify = () => {
        if (latest === undefined || !holds(latest)) return;
        clearTimeout(timeout);
        notify = () => {};
        resolve(latest);
      };
      notify();
    });
  return { until, interrupt: subscription.interrupt };
}

export const workflowDefinitionsFlow = {
  name: "workflow-definitions",
  threads: true,
  async run({ startPeer }, recordValue) {
    const server = await startPeer();
    // The runner masks the folder of its own server, not of this one.
    const folder = JSON.stringify(server.tmp).slice(1, -1);
    const record = (step, value) =>
      recordValue(step, JSON.parse(JSON.stringify(value).replaceAll(folder, "<PEER>")));
    try {
      const request = async (method, payload) =>
        unwrapExit(await server.client.request(method, payload), method);
      await request("server.updateSettings", { patch: { workflowsEnabled: true } });
      const read = async (step) => {
        const files = await request("workflows.getDefinition", {});
        // How often the folder was loaded depends on the file events.
        const { revision: _, ...rest } = files;
        record(step, rest);
        return files;
      };
      const runs = follow(server.client, "workflows.subscribe");
      const counts = follow(server.client, "workflows.counts");
      const first = await runs.until("the first runs", () => true);
      record("runs at the start", first.runs);
      record("counts at the start", await counts.until("the first counts", () => true));
      let revision = (await request("workflows.getDefinition", {})).revision;

      /** A change, its answer, and the snapshot that subscribers get of it. */
      const change = async (step, method, payload) => {
        const result = await request(method, payload);
        record(step, result);
        if (result.changed) {
          const told = await runs.until(
            `subscribers to hear of ${step}`,
            ({ definition }) => (definition?.revision ?? 0) > revision,
          );
          revision = told.definition.revision;
          record(`told after ${step}`, told.definition.problem ?? null);
        }
        return result;
      };
      const save = (step, name, source) =>
        change(step, "workflows.saveDefinition", { name, source });
      const workflowsOf = async (name) => {
        const { files } = await request("workflows.getDefinition", {});
        return files.find((file) => file.name === name)?.workflows;
      };

      await save(
        "a kind the workflow does not declare",
        "sorter.ts",
        sorter(', asks: { feature: "Feature wanted?" }'),
      );
      await save("a kind on a workflow that declares none", "sorter.ts", sorter(""));
      const refused = await save(
        "a kind with no label",
        "sorter.ts",
        sorter(', asks: { feature: "" }'),
      );
      expect(
        refused.problems[0]?.message.includes('asks gives the kind "feature" no label'),
        "The refusal of a kind with no label",
        refused,
      );
      expectEqual(await workflowsOf("sorter.ts"), ["sorter@1"], "What the sorter defines");

      const stuck = await save("a file that never finishes loading", "slow.ts", SLOW);
      expect(
        stuck.problems[0]?.message.includes("did not finish loading"),
        "The file is given up on",
        stuck,
      );
      const next = await save("the file after it", "next.ts", NEXT);
      expectEqual(next, { changed: true, problems: [] }, "The file after it");
      expectEqual(await workflowsOf("next.ts"), ["next@1"], "What the file after it defines");

      // No import and no export: Node loads it as CommonJS, which it keeps by path.
      await save("a file without imports or exports", "plain.js", workflow("once"));
      await save("that file, changed", "plain.js", workflow("twice"));
      expectEqual(await workflowsOf("plain.js"), ["twice@1"], "What the changed file defines");
      await read("the files");

      await save("a file that does not parse", "broken.ts", "T3.workflow(\n  'x',\n];\n");
      await save("a workflow defined twice", "again.ts", workflow("next"));
      await save("a name that is a path", "../out.ts", workflow("out"));
      await change("delete a file", "workflows.deleteDefinition", { name: "plain.js" });
      await change("delete a file that is not there", "workflows.deleteDefinition", {
        name: "plain.js",
      });
      await change("delete a path", "workflows.deleteDefinition", { name: "../out.ts" });
      await read("the files at the end");
      runs.interrupt();
      counts.interrupt();
    } finally {
      await server.stop();
    }
  },
};

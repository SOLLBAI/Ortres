// Runs Node's real makeClaudeQueryOptions (ClaudeAdapterV2.ts) and compileClaudeModelSelection on
// the fake inputs of scenarios.json. A callback in an input is written `true`; in the output a
// callback is `true` again and a hook group's `hooks` is its `hookCount`, as
// rust/fixtures/claude_launch/scenarios.json writes options.
// Usage, from a directory whose node_modules is a checkout's apps/server/node_modules:
//   ORTRES_SRC=file:///<checkout>/apps/server/src/ node record.mts scenarios.json > node.ndjson
import { readFileSync } from "node:fs";

const src = process.env.ORTRES_SRC;
const { makeClaudeQueryOptions } = await import(
  src + "orchestration-v2/Adapters/ClaudeAdapterV2.ts"
);
const { compileClaudeModelSelection } = await import(src + "claudeModelOptions.ts");
const scenarios = JSON.parse(readFileSync(process.argv[2], "utf8"));
const callback = async () => ({});
const CALLBACKS = ["canUseTool", "onUserDialog", "onElicitation", "onStop"];

const revive = (input: Record<string, unknown>) =>
  Object.fromEntries(
    Object.entries(input).map(([key, value]) => [
      key,
      CALLBACKS.includes(key) && value === true ? callback : value,
    ]),
  );

const plain = (options: Record<string, unknown>) =>
  Object.fromEntries(
    Object.entries(options).map(([key, value]) => {
      if (typeof value === "function") return [key, true];
      if (key === "hooks") {
        return [
          key,
          Object.fromEntries(
            Object.entries(value as Record<string, any[]>).map(([event, groups]) => [
              event,
              groups.map(({ hooks, ...group }) => ({ hookCount: hooks.length, ...group })),
            ]),
          ),
        ];
      }
      return [key, value];
    }),
  );

for (const scenario of scenarios) {
  const compiled = compileClaudeModelSelection(scenario.input.modelSelection);
  const options = makeClaudeQueryOptions(revive(scenario.input));
  console.log(
    JSON.stringify({
      name: scenario.name,
      compiled: {
        apiModelId: compiled.apiModelId,
        effort: compiled.effort ?? null,
        settings: compiled.settings,
        pinnedAlias: compiled.pinnedAlias ?? null,
      },
      options: plain(options),
    }),
  );
}

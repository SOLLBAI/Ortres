// @effect-diagnostics nodeBuiltinImport:off globalConsole:off
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import * as Context from "effect/Context";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Predicate from "effect/Predicate";
// oxlint-disable-next-line t3code/no-raw-mcp-registration -- reads the tools McpHttpServer registered and registers none.
import { McpSchema, McpServer } from "effect/ai";
import { t3McpServerInstructions } from "@ortres/provider-core/server/orchestrationInstructions";
import { TEAM_AUTO_HANDOUT } from "@ortres/shared/teamWork";

import * as McpHttpServer from "../src/mcp/McpHttpServer.ts";
import { layerToolHandlerServices } from "../src/mcp/McpHttpServer.testkit.ts";
import * as McpInvocationContext from "../src/mcp/McpInvocationContext.ts";

const repoRoot = NodePath.resolve(import.meta.dirname, "../../..");
const toolkitsDir = NodePath.resolve(import.meta.dirname, "../src/mcp/toolkits");
const schemaPath = NodePath.join(repoRoot, "rust/schema/mcp-tools.json");

/** The order of `McpHttpServer.layerTools`. The layers build side by side, so a server that starts
 * can mix it up, and this file must not change by chance. */
const TOOLKITS = [
  "preview",
  "orchestrator",
  "thread",
  "workflow",
  "attachment",
  "project",
  "environment",
  "theme",
  "previewControls",
  "worktree",
  "pullRequests",
  "issues",
  "tasks",
  "device",
  "html",
  "message",
  "team",
  "toolSearch",
];

/** The place of each tool's toolkit in that order. */
const toolkitPlaces = async (): Promise<ReadonlyMap<string, number>> => {
  const places = new Map<string, number>();
  for (const [place, folder] of TOOLKITS.entries()) {
    const module: object = await import(`${toolkitsDir}/${folder}/tools.ts`);
    for (const exported of Object.values(module)) {
      if (!Predicate.hasProperty(exported, "tools")) continue;
      for (const name of Object.keys(Object(exported.tools))) places.set(name, place);
    }
  }
  return places;
};

/** The rule that hides a tool, by which ortresd knows it. */
const enabledWhenName = (annotations: Context.Context<never>) => {
  const enabledWhen = Context.getOrUndefined(annotations, McpSchema.EnabledWhen);
  if (enabledWhen === undefined) return undefined;
  if (enabledWhen === McpInvocationContext.hiddenWithoutAutoHandout) {
    return TEAM_AUTO_HANDOUT ? "hiddenOutsideTeams" : "never";
  }
  const found = Object.entries(McpInvocationContext).find(([, value]) => value === enabledWhen);
  if (found === undefined) throw new Error("A tool is hidden by a rule ortresd does not know");
  return found[0];
};

const layerRegistered = Layer.merge(McpHttpServer.layerTools, McpHttpServer.layerToolSearch).pipe(
  Layer.provideMerge(McpHttpServer.layerInProcessMcpServer),
  Layer.provide(layerToolHandlerServices),
);

/** What `tools/list` says of each tool, in its order. */
const registeredTools = Effect.gen(function* () {
  const { tools } = yield* McpServer.McpServer;
  return tools.map(({ tool, annotations }) => {
    const enabledWhen = enabledWhenName(annotations);
    return {
      name: tool.name,
      ...(enabledWhen === undefined ? {} : { enabledWhen }),
      description: tool.description ?? "",
      inputSchema: tool.inputSchema,
      // The protocol version ortresd answers has only object schemas.
      ...(tool.outputSchema?.type === "object" ? { outputSchema: tool.outputSchema } : {}),
      annotations: tool.annotations,
      ...(tool._meta === undefined ? {} : { _meta: tool._meta }),
    };
  });
}).pipe(Effect.provide(layerRegistered), Effect.scoped);

const generate = async (): Promise<Map<string, string>> => {
  const places = await toolkitPlaces();
  const placeOf = ({ name }: { readonly name: string }) => {
    const place = places.get(name);
    if (place === undefined) throw new Error(`Add the toolkit of ${name} to TOOLKITS`);
    return place;
  };
  const registered = await Effect.runPromise(registeredTools);
  const tools = registered.toSorted((a, b) => placeOf(a) - placeOf(b));
  const document = {
    tools,
    instructions: {
      base: t3McpServerInstructions({ hasPreview: false, hasDeviceTools: false }),
      preview: t3McpServerInstructions({ hasPreview: true, hasDeviceTools: false }),
      device: t3McpServerInstructions({ hasPreview: false, hasDeviceTools: true }),
      previewAndDevice: t3McpServerInstructions({ hasPreview: true, hasDeviceTools: true }),
    },
  };

  const files = new Map<string, string>();
  files.set(schemaPath, `${JSON.stringify(document, null, 2)}\n`);
  return files;
};

const relative = (path: string) => NodePath.relative(repoRoot, path).split(NodePath.sep).join("/");

if (process.argv.includes("--check")) {
  const files = await generate();
  const differing: string[] = [];
  for (const [path, content] of files) {
    const onDisk = NodeFS.existsSync(path) ? NodeFS.readFileSync(path, "utf8") : null;
    if (onDisk !== content) differing.push(relative(path));
  }
  if (differing.length > 0) {
    for (const path of differing.sort()) console.log(path);
    process.exit(1);
  }
  console.log("rust mcp tools up to date");
} else {
  const files = await generate();
  for (const [path, content] of files) {
    NodeFS.mkdirSync(NodePath.dirname(path), { recursive: true });
    NodeFS.writeFileSync(path, content);
  }
}

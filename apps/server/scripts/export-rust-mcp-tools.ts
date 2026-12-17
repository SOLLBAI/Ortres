// @effect-diagnostics nodeBuiltinImport:off globalConsole:off
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";
import * as NodeURL from "node:url";

import * as Context from "effect/Context";
import * as Option from "effect/Option";
import { Tool } from "effect/ai";
import { t3McpServerInstructions } from "@ortres/provider-core/server/orchestrationInstructions";

import { advertisedJsonSchema } from "../src/mcp/advertisedJsonSchema.ts";

const repoRoot = NodePath.resolve(import.meta.dirname, "../../..");
const toolkitsDir = NodePath.resolve(import.meta.dirname, "../src/mcp/toolkits");
const schemaPath = NodePath.join(repoRoot, "rust/schema/mcp-tools.json");

const isRecord = (value: unknown): value is Record<string, unknown> =>
  typeof value === "object" && value !== null && !Array.isArray(value);

const isTool = (value: unknown): value is Tool.Any =>
  isRecord(value) && typeof value.name === "string" && isRecord(value.annotations);

const toolkitTools = (value: unknown): Record<string, unknown> | undefined => {
  if (value === null || (typeof value !== "object" && typeof value !== "function"))
    return undefined;
  const tools: unknown = (value as { readonly tools?: unknown }).tools;
  return isRecord(tools) ? tools : undefined;
};

const toolEntry = (tool: Tool.Any) => {
  const title = Option.getOrUndefined(Context.getOption(tool.annotations, Tool.Title));
  const readOnlyHint = Context.get(tool.annotations, Tool.Readonly);
  return {
    name: tool.name,
    description: Tool.getDescription(tool) ?? "",
    inputSchema: advertisedJsonSchema(tool),
    annotations: {
      ...(title !== undefined ? { title } : {}),
      readOnlyHint,
      destructiveHint: Context.getOrUndefined(tool.annotations, Tool.Destructive) ?? !readOnlyHint,
      idempotentHint: Context.get(tool.annotations, Tool.Idempotent),
      openWorldHint: Context.get(tool.annotations, Tool.OpenWorld),
    },
  };
};

const generate = async (): Promise<Map<string, string>> => {
  const toolkitDirectories = NodeFS.readdirSync(toolkitsDir, { withFileTypes: true })
    .filter((entry) => entry.isDirectory())
    .map((entry) => entry.name)
    .sort();

  const toolsByName = new Map<string, ReturnType<typeof toolEntry>>();
  for (const directory of toolkitDirectories) {
    const toolsPath = NodePath.join(toolkitsDir, directory, "tools.ts");
    const module: unknown = await import(NodeURL.pathToFileURL(toolsPath).href);
    if (!isRecord(module)) continue;
    for (const exportName of Object.keys(module).sort()) {
      if (!exportName.endsWith("Toolkit")) continue;
      const toolkit = module[exportName];
      const toolkitRecord = toolkitTools(toolkit);
      if (toolkitRecord === undefined) continue;
      for (const tool of Object.values(toolkitRecord)) {
        if (!isTool(tool)) continue;
        const entry = toolEntry(tool);
        const seen = toolsByName.get(entry.name);
        if (seen !== undefined) {
          if (JSON.stringify(seen) !== JSON.stringify(entry)) {
            throw new Error(`MCP tool ${entry.name} differs between toolkits`);
          }
          continue;
        }
        toolsByName.set(entry.name, entry);
      }
    }
  }

  const tools = [...toolsByName.values()].sort((left, right) =>
    left.name < right.name ? -1 : left.name > right.name ? 1 : 0,
  );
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

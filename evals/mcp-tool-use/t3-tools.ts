// @effect-diagnostics nodeBuiltinImport:off
/**
 * T3's MCP tools as ortresd serves them, read from the catalog it embeds. The names, descriptions,
 * input schemas, annotations and hiding rules are never copied here.
 */
import * as NodeFS from "node:fs";
import * as Option from "effect/Option";

type Json = Readonly<Record<string, unknown>>;
export interface CatalogTool {
  readonly name: string;
  readonly description: string;
  readonly inputSchema: Json;
  readonly annotations?: Json | undefined;
  readonly _meta?: Json | undefined;
  /** The `McpInvocationContext` rule that hides the tool from some callers. */
  readonly enabledWhen?: string | undefined;
}

const catalog = JSON.parse(
  NodeFS.readFileSync(new URL("../../rust/schema/mcp-tools.json", import.meta.url), "utf8"),
) as { readonly tools: ReadonlyArray<CatalogTool> };

export const TEAM_WORKFLOW_APPLY = "t3_team_workflow_apply";
/** The cases exercise neither the rest of the team tools nor workflows, tasks or tool search. */
const LEFT_OUT = /^(?:team_|t3_team_|t3_task_|t3_workflow$|tool_search$)/;

/** The tools this eval offers, in the order ortresd lists them; the team workflow tool is last. */
export const catalogTools: ReadonlyArray<CatalogTool> = [
  ...catalog.tools.filter((tool) => !LEFT_OUT.test(tool.name)),
  ...catalog.tools.filter((tool) => tool.name === TEAM_WORKFLOW_APPLY),
];

const named = (pattern: RegExp) =>
  new Set(catalogTools.map((tool) => tool.name).filter((name) => pattern.test(name)));
export const PREVIEW_TOOL_NAMES = named(/^(?:t3_)?preview_/);
export const DEVICE_TOOL_NAMES = named(/^device_/);
/** T3's pull request, CI and issue tools. */
export const FORGE_TOOL_NAMES = named(/pull_request|issue|^ci_/);
export const toolsHiddenBy = (rule: string) =>
  catalogTools.filter((tool) => tool.enabledWhen === rule).map((tool) => tool.name);

const isRecord = (value: unknown): value is Json =>
  typeof value === "object" && value !== null && !Array.isArray(value);
const list = (value: unknown): ReadonlyArray<unknown> => (Array.isArray(value) ? value : []);
const typeOf = (value: unknown) =>
  value === null
    ? "null"
    : Array.isArray(value)
      ? "array"
      : Number.isInteger(value)
        ? "integer"
        : typeof value;
const within = (
  schema: Json,
  key: string,
  value: number,
  ok: (value: number, at: number) => boolean,
) => typeof schema[key] !== "number" || ok(value, schema[key]);

/** `value` as `schema` reads it, without the keys the schema does not declare. */
const decode = (schema: unknown, value: unknown): Option.Option<unknown> => {
  if (!isRecord(schema)) return Option.some(value);
  if (Array.isArray(schema.anyOf)) {
    for (const branch of schema.anyOf) {
      const decoded = decode(branch, value);
      if (Option.isNone(decoded)) continue;
      // ortresd reads a record of provider options as the list of `{ id, value }`.
      const asList =
        isRecord(branch) &&
        isRecord(branch.additionalProperties) &&
        schema.anyOf.some((other) => isRecord(other) && isOptionList(other)) &&
        isRecord(decoded.value);
      return asList
        ? Option.some(
            Object.entries(decoded.value as Json).map(([id, option]) => ({ id, value: option })),
          )
        : decoded;
    }
    return Option.none();
  }
  if (schema.const !== undefined && value !== schema.const) return Option.none();
  if (Array.isArray(schema.enum) && !schema.enum.includes(value)) return Option.none();
  const type = schema.type;
  if (typeof type === "string") {
    const actual = typeOf(value);
    if (type === "number" ? actual !== "number" && actual !== "integer" : type !== actual) {
      return Option.none();
    }
  }
  if (typeof value === "string") {
    return within(schema, "minLength", value.length, (length, min) => length >= min) &&
      within(schema, "maxLength", value.length, (length, max) => length <= max) &&
      (typeof schema.pattern !== "string" || new RegExp(schema.pattern).test(value))
      ? Option.some(value)
      : Option.none();
  }
  if (typeof value === "number") {
    return within(schema, "minimum", value, (n, min) => n >= min) &&
      within(schema, "maximum", value, (n, max) => n <= max) &&
      within(schema, "exclusiveMinimum", value, (n, min) => n > min) &&
      within(schema, "exclusiveMaximum", value, (n, max) => n < max)
      ? Option.some(value)
      : Option.none();
  }
  if (Array.isArray(value)) {
    if (
      !within(schema, "minItems", value.length, (length, min) => length >= min) ||
      !within(schema, "maxItems", value.length, (length, max) => length <= max)
    ) {
      return Option.none();
    }
    return Option.all(value.map((item) => decode(schema.items, item)));
  }
  return isRecord(value) ? decodeObject(schema, value) : Option.some(value);
};

const isOptionList = (schema: Json) =>
  schema.type === "array" &&
  isRecord(schema.items) &&
  isRecord(schema.items.properties) &&
  "id" in schema.items.properties &&
  "value" in schema.items.properties;

const decodeObject = (schema: Json, value: Json): Option.Option<unknown> => {
  const properties = isRecord(schema.properties) ? schema.properties : undefined;
  const required = new Set(list(schema.required));
  // The fields a tagged union requires of each tag.
  for (const condition of list(schema.allOf)) {
    if (!isRecord(condition) || !isRecord(condition.if)) continue;
    const tags = isRecord(condition.if.properties) ? Object.entries(condition.if.properties) : [];
    if (tags.every(([key, tag]) => isRecord(tag) && value[key] === tag.const)) {
      for (const key of list(condition.required)) required.add(key);
    }
  }
  for (const key of required) {
    if (typeof key === "string" && value[key] === undefined) return Option.none();
  }
  if (properties === undefined && !isRecord(schema.additionalProperties)) {
    return Option.some(value);
  }
  const entries: Array<readonly [string, unknown]> = [];
  const keys = properties === undefined ? Object.keys(value) : Object.keys(properties);
  for (const key of keys) {
    const field = value[key];
    // `null` stands for an optional field that was left out.
    if (field === undefined || (field === null && !required.has(key))) continue;
    const decoded = decode(properties?.[key] ?? schema.additionalProperties, field);
    if (Option.isNone(decoded)) return Option.none();
    entries.push([key, decoded.value]);
  }
  return Option.some(Object.fromEntries(entries));
};

/** Fields some providers send as JSON text, which ortresd also reads. */
const JSON_TEXT_FIELDS: Readonly<Record<string, string>> = {
  delegate_task: "target",
  schedule_task: "schedule",
};

const parseJson = (text: string): unknown => {
  try {
    return JSON.parse(text);
  } catch {
    return text;
  }
};

/** A call's arguments as the tool takes them, or none where the tool refuses them. */
export const decodeArguments = (tool: CatalogTool, input: unknown): Option.Option<unknown> => {
  const field = JSON_TEXT_FIELDS[tool.name];
  const text = field !== undefined && isRecord(input) ? input[field] : undefined;
  return decode(
    tool.inputSchema,
    field !== undefined && typeof text === "string"
      ? { ...(input as Json), [field]: parseJson(text) }
      : input,
  );
};

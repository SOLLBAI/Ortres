#![allow(dead_code)]

//! Port of `packages/provider-pi/src/server/mcpExtensionSource.ts`.
//!
//! The extension is TypeScript that Pi runs, so only its assembly is Rust: the text is carried
//! verbatim and the same inputs are interpolated.

pub mod follows_public_tool;

use serde_json::Value;

pub const PI_T3_MCP_EXTENSION_FILENAME: &str = "pi-t3-mcp-extension.ts";

pub const T3_MCP_URL_ENV: &str = "T3_MCP_URL";
pub const T3_MCP_BEARER_ENV: &str = "T3_MCP_BEARER_TOKEN";
pub const T3_PI_RUNTIME_MODE_ENV: &str = "T3_PI_RUNTIME_MODE";
pub const T3_PI_MCP_EXTENSION_PATH_ENV: &str = "T3_PI_MCP_EXTENSION_PATH";
pub const T3_PI_TOOL_PROFILE_ENV: &str = "T3_PI_TOOL_PROFILE";
pub const PI_T3_SERVICE_TIER_COMMAND: &str = "t3-service-tier";
pub const PI_T3_AGENT_INSTRUCTIONS_COMMAND: &str = "t3-agent-instructions";

/// JSON keeps the instructions' newlines in a one-line slash command; empty clears them.
pub fn pi_agent_instructions_command(instructions: &str) -> String {
    let command = format!("/{PI_T3_AGENT_INSTRUCTIONS_COMMAND}");
    if instructions.is_empty() {
        command
    } else {
        format!("{command} {}", json_string(instructions))
    }
}

/// These tools trigger file-change approvals, bypassed by Auto-accept edits.
pub const PI_FILE_CHANGE_TOOLS: [&str; 2] = ["edit", "write"];

/// `LEAN_MCP_TOOL_NAMES` from `@ortres/provider-core/server/mcpToolProfile` (#1912).
pub const LEAN_MCP_TOOL_NAMES: [&str; 33] = [
    "orchestrator_capabilities",
    "delegate_task",
    "task_status",
    "task_cancel",
    "request_secret",
    "schedule_task",
    "list_scheduled_tasks",
    "delete_scheduled_task",
    "create_threads",
    "t3_thread_launch",
    "t3_agent_profiles",
    "t3_thread_list",
    "t3_thread_read",
    "t3_thread_update",
    "t3_thread_send",
    "t3_thread_wait",
    "t3_thread_interrupt",
    "t3_thread_search",
    "t3_thread_configure",
    "t3_thread_organize",
    "t3_pending_request",
    "t3_environment_links",
    "t3_environment_link",
    "t3_environment_unlink",
    "t3_project_list",
    "t3_project_read",
    "t3_project_create",
    "t3_project_update",
    "t3_project_delete",
    "t3_project_clone",
    "t3_worktree_handoff",
    "t3_worktree_status",
    "t3_worktree_list",
];

/// `T3_CODE_ORCHESTRATION_INSTRUCTIONS` (the template trims it).
pub fn orchestration_instructions() -> String {
    crate::runtime_instructions::t3_code_orchestration_instructions()
}

/// `T3_CODE_LEAN_ORCHESTRATION_INSTRUCTIONS` (the template trims it). The lean tool profile has
/// no HTML render or preview tools, so it skips the visuals section.
pub fn lean_orchestration_instructions() -> String {
    let sections: Vec<&str> = crate::runtime_instructions::T3_CODE_ORCHESTRATION_SECTIONS
        .into_iter()
        .filter(|section| !section.starts_with("### Visuals"))
        .collect();
    format!("\n\n{}\n", sections.join("\n\n"))
}

/// `PULL_REQUEST_LINKING_INSTRUCTIONS` (`runtimeInstructions`, #1915).
pub fn pull_request_linking_instructions() -> &'static str {
    crate::runtime_instructions::PULL_REQUEST_LINKING_INSTRUCTIONS
}

fn json_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_default()
}

fn json_string_array(values: &[&str]) -> String {
    let items: Vec<Value> = values
        .iter()
        .map(|v| Value::String((*v).to_string()))
        .collect();
    serde_json::to_string(&items).unwrap_or_default()
}

/// `PI_T3_MCP_EXTENSION_SOURCE`: the embedded Pi extension, assembled from the
/// same interpolated inputs as the TS template literal.
pub fn pi_t3_mcp_extension_source() -> String {
    let gateway = crate::server_gateway_extension_source::PI_T3_GATEWAY_PROVIDER_SNIPPET;
    let compaction =
        crate::server_cache_compaction_extension_source::PI_T3_CACHE_COMPACTION_SNIPPET;
    format!(
        r#"import {{ stripFrontmatter, type ExtensionAPI, type ExtensionContext }} from "@earendil-works/pi-coding-agent";
import * as NodeCrypto from "node:crypto";
import * as NodeFSP from "node:fs/promises";
import * as NodePath from "node:path";
import {{ Type }} from "typebox";

const URL_ENV = {url_env};
const TOKEN_ENV = {token_env};
const RUNTIME_MODE_ENV = {runtime_env};
const EXTENSION_PATH_ENV = {extension_path_env};
const TOOL_PROFILE_ENV = {tool_profile_env};
const LEAN_TOOLS = new Set({lean_tools});
const ORCHESTRATION_INSTRUCTIONS = {orchestration};
const LEAN_ORCHESTRATION_INSTRUCTIONS = {lean_orchestration};
const PULL_REQUEST_LINKING_INSTRUCTIONS = {pr_linking};
const SERVICE_TIER_COMMAND = {service_tier};
const AGENT_INSTRUCTIONS_COMMAND = {agent_instructions};
const PROTOCOL = "2025-06-18";
const READ_ONLY_TOOLS = new Set(["read", "grep", "find", "ls"]);
const FILE_CHANGE_TOOLS = new Set({file_change_tools});

type RuntimeMode = "approval-required" | "auto-accept-edits" | "auto" | "full-access";

type JsonValue = string | number | boolean | null | JsonValue[] | {{ [key: string]: JsonValue }};

type JsonRpcResponse = {{
  readonly id?: number | string;
  readonly result?: JsonValue;
  readonly error?: {{ readonly message?: string }};
}};

type McpTool = {{
  readonly name: string;
  readonly description?: string;
  readonly inputSchema?: Record<string, unknown>;
  readonly annotations?: {{ readonly readOnlyHint?: boolean }};
  readonly outputSchema?: Record<string, unknown>;
}};

function env(name: string): string | undefined {{
  const value = process.env[name];
  return value && value.length > 0 ? value : undefined;
}}

function runtimeMode(): RuntimeMode {{
  const value = env(RUNTIME_MODE_ENV);
  return value === "approval-required" ||
    value === "auto-accept-edits" ||
    value === "auto" ||
    value === "full-access"
    ? value
    : "full-access";
}}

// T3 keys "Always allow this session" on this text, so a cut summary ends with the
// full input's hash: calls that differ only past the cut get separate grants.
function toolInputSummary(input: unknown): string {{
  let text: string;
  try {{
    text = JSON.stringify(input, null, 2) ?? String(input);
  }} catch {{
    text = String(input);
  }}
  if (text.length <= 4_000) return text;
  const hash = NodeCrypto.createHash("sha256").update(text, "utf16le").digest("hex");
  return text.slice(0, 4_000) + "\n... " + (text.length - 4_000) +
    " more characters not shown (sha256 " + hash + ")";
}}

function parseSseOrJson(body: string, contentType: string): JsonRpcResponse {{
  if (contentType.includes("text/event-stream")) {{
    for (const line of body.split("\n")) {{
      const trimmed = line.startsWith("data:") ? line.slice(5).trim() : "";
      if (trimmed.length === 0) continue;
      const parsed = JSON.parse(trimmed) as JsonRpcResponse;
      if (parsed.id !== undefined || parsed.result !== undefined || parsed.error !== undefined) {{
        return parsed;
      }}
    }}
    throw new Error("MCP SSE response had no JSON-RPC payload.");
  }}
  return JSON.parse(body) as JsonRpcResponse;
}}

function jsonSchemaToTypebox(schema: Record<string, unknown> | undefined) {{
  const unsafe = (Type as {{ Unsafe?: (value: unknown) => unknown }}).Unsafe;
  if (typeof unsafe === "function" && schema !== undefined) {{
    // Zero-argument MCP tools may omit "properties", which some OpenAI-compatible
    // servers reject. Declare it, as Pi does for its own MCP tools.
    return unsafe({{
      ...schema,
      type: schema.type ?? "object",
      ...(schema.properties === undefined ? {{ properties: {{}} }} : {{}}),
    }});
  }}
  return Type.Object({{}}, {{ additionalProperties: true }});
}}

type ModelContent =
  | {{ type: "text"; text: string }}
  | {{ type: "image"; data: string; mimeType: string }};

function mcpModelContent(result: unknown): ModelContent[] {{
  if (result === null || result === undefined) return [];
  if (typeof result !== "object") return [{{ type: "text", text: String(result) }}];
  const record = result as {{
    readonly content?: ReadonlyArray<{{
      readonly type?: string;
      readonly text?: string;
      readonly data?: string;
      readonly mimeType?: string;
    }}>;
    readonly structuredContent?: unknown;
  }};
  const content: ModelContent[] = [];
  if (Array.isArray(record.content)) {{
    for (const part of record.content) {{
      if (part?.type === "text" && typeof part.text === "string") {{
        content.push({{ type: "text", text: part.text }});
      }} else if (part?.type === "image" && typeof part.data === "string" && typeof part.mimeType === "string") {{
        content.push({{ type: "image", data: part.data, mimeType: part.mimeType }});
      }}
    }}
  }}
  // Structured output belongs to scripts. Only use it as model text when
  // the server supplied no model-facing blocks, matching Pi's native MCP tools.
  if (content.length === 0) {{
    content.push({{ type: "text", text: JSON.stringify(record.structuredContent ?? result) }});
  }}
  return content;
}}

function mcpScriptResult(result: JsonValue | undefined) {{
  if (typeof result !== "object" || result === null || Array.isArray(result)) return result;
  const {{ _meta: _ignored, ...scriptResult }} = result;
  return scriptResult;
}}

function mcpOutputSchema(tool: McpTool) {{
  return jsonSchemaToTypebox({{
    type: "object",
    properties: {{
      content: {{ type: "array", items: {{ type: "object" }} }},
      ...(tool.outputSchema === undefined ? {{}} : {{ structuredContent: tool.outputSchema }}),
      isError: {{ type: "boolean" }},
      _meta: {{ type: "object" }},
    }},
    required: ["content"],
  }});
}}

function isMcpToolError(result: unknown): boolean {{
  return (
    typeof result === "object" &&
    result !== null &&
    "isError" in result &&
    result.isError === true
  );
}}

function createMcpClient(endpoint: string, token: string) {{
  let nextId = 1;
  let sessionId: string | undefined;

  const headers = (): Record<string, string> => {{
    const next: Record<string, string> = {{
      accept: "application/json, text/event-stream",
      authorization: token.startsWith("Bearer ") ? token : `Bearer ${{token}}`,
      "content-type": "application/json",
      // Effect's HTTP MCP rejects post-initialize requests without this
      // (400). The worktree client in McpHttpServer tests sends the same
      // header; initialize itself does not require it.
      "mcp-protocol-version": PROTOCOL,
    }};
    if (sessionId !== undefined) next["mcp-session-id"] = sessionId;
    return next;
  }};

  const request = async (method: string, params?: unknown, signal?: AbortSignal) => {{
    const id = nextId++;
    const response = await fetch(endpoint, {{
      method: "POST",
      headers: headers(),
      body: JSON.stringify({{ jsonrpc: "2.0", id, method, params }}),
      signal,
    }});
    const nextSession = response.headers.get("mcp-session-id");
    if (nextSession) sessionId = nextSession;
    const body = await response.text();
    if (!response.ok) {{
      throw new Error(`MCP ${{method}} failed (${{response.status}}): ${{body.slice(0, 400)}}`);
    }}
    if (body.length === 0) return undefined;
    const parsed = parseSseOrJson(body, response.headers.get("content-type") ?? "");
    if (parsed.error) {{
      throw new Error(parsed.error.message ?? `MCP ${{method}} returned an error`);
    }}
    return parsed.result;
  }};

  const notify = async (method: string, params?: unknown, signal?: AbortSignal) => {{
    await fetch(endpoint, {{
      method: "POST",
      headers: headers(),
      body: JSON.stringify({{ jsonrpc: "2.0", method, params }}),
      signal,
    }});
  }};

  return {{
    async connect(signal?: AbortSignal) {{
      await request(
        "initialize",
        {{
          protocolVersion: PROTOCOL,
          capabilities: {{}},
          clientInfo: {{ name: "t3-pi-mcp", version: "1.0.0" }},
        }},
        signal,
      );
      await notify("notifications/initialized", {{}}, signal).catch(() => undefined);
    }},
    async listTools(signal?: AbortSignal) {{
      const tools: McpTool[] = [];
      let cursor: string | undefined;
      do {{
        const result = (await request(
          "tools/list",
          cursor === undefined ? {{}} : {{ cursor }},
          signal,
        )) as {{ tools?: McpTool[]; nextCursor?: string }} | undefined;
        tools.push(...(result?.tools ?? []));
        cursor = result?.nextCursor;
      }} while (cursor);
      return tools;
    }},
    async callTool(name: string, args: Record<string, unknown>, signal?: AbortSignal) {{
      return request("tools/call", {{ name, arguments: args }}, signal);
    }},
  }};
}}

// ---- T3 gateway provider registration (see gatewayExtensionSource.ts) ----
{gateway}
// ---- end T3 gateway provider registration ----

{compaction}

export default async function t3McpExtension(pi: ExtensionAPI) {{
  registerT3GatewayProvider(pi);
  registerT3CacheCompaction(pi);
  // RPC has no trust prompt, so Pi skips an untrusted folder's protected resources. Session
  // replacement reruns this factory without project_trust, and T3 drops notices outside a turn,
  // so check each session's first turn. An explicit --no-approve is deliberate and stays quiet.
  let projectTrustChecked = false;
  pi.on("before_agent_start", (event, ctx) => {{
    if (!projectTrustChecked) {{
      projectTrustChecked = true;
      if (!ctx.isProjectTrusted() && !process.argv.some((arg) => arg === "--no-approve" || arg === "-na"))
        ctx.ui.notify(
          `Pi did not load project settings, extensions, skills, prompts, MCP servers or system prompt files for ${{ctx.cwd}} because the folder is not trusted. To load them, run the configured Pi binary there with the same PI_CODING_AGENT_DIR (if set), trust the folder or its parent with /trust, then start a new thread in that same worktree. To trust every project, add --approve to Pi's launch arguments in Ortres settings; to keep them off without this notice, add --no-approve.`,
          "warning",
        );
    }}
    // Without T3's MCP server the orchestration guidance below is never registered.
    if (!agentInstructions || orchestrationCarriesAgentInstructions) return;
    const sections = event.systemPromptOptions?.sections;
    if (sections && typeof sections === "object" && event.systemPromptOptions?.forceSystemPrompt === undefined) {{
      // A full prompt override bypasses Pi's later section rendering.
      sections.t3_code_agent_profile = agentInstructions;
      return;
    }}
    return {{ systemPrompt: event.systemPrompt + "\n\n" + agentInstructions }};
  }});

  // Keep skill chips in the request. Pi expands only one leading /skill:
  // command, so use its own frontmatter loader for every selected chip here.
  pi.on("input", async (event, ctx) => {{
    if (!event.text.includes("$")) return;
    const commands = pi.getCommands().filter((command) => command.source === "skill");
    const nativeSkill = /^\/skill:([^ ]+)(?: |$)/.exec(event.text)?.[1];
    const seen = new Set<string>(nativeSkill === undefined ? [] : [nativeSkill]);
    const blocks: string[] = [];
    for (const match of event.text.matchAll(/(^|\s)\$([^\s]+)(?=\s|$)/g)) {{
      const name = match[2];
      if (name === undefined || seen.has(name)) continue;
      const command = commands.find((candidate) => candidate.name === "skill:" + name);
      if (command === undefined) continue;
      seen.add(name);
      const path = command.sourceInfo.path;
      try {{
        const body = stripFrontmatter(await NodeFSP.readFile(path, "utf8")).trim();
        blocks.push(
          `<skill name="${{name}}" location="${{path}}">\nReferences are relative to ${{NodePath.dirname(path)}}.\n\n${{body}}\n</skill>`,
        );
      }} catch {{
        ctx.ui.notify(`Could not load skill ${{name}} from ${{path}}.`, "error");
      }}
    }}
    if (blocks.length === 0) return;
    return {{
      action: "transform",
      text: event.text + "\n\n" + blocks.join("\n\n"),
      images: event.images,
    }};
  }});

  // Pi has no service tier setting, so T3 sets one through this command before each turn.
  // Only a tier the active model advertises is sent; Standard sends none.
  let serviceTier: string | undefined;
  pi.registerCommand(SERVICE_TIER_COMMAND, {{
    description: "Set the service tier Ortres sends with provider requests",
    handler: async (args) => {{
      serviceTier = args.trim() || undefined;
    }},
  }});

  // The thread's agent profile, which T3 sets before each turn as JSON so newlines survive.
  let agentInstructions = "";
  let orchestrationCarriesAgentInstructions = false;
  pi.registerCommand(AGENT_INSTRUCTIONS_COMMAND, {{
    description: "Set the agent profile instructions Ortres adds to the system prompt",
    handler: async (args) => {{
      const encoded = args.trim();
      agentInstructions = encoded ? String(JSON.parse(encoded)) : "";
    }},
  }});

  pi.on("before_provider_request", (event, ctx) => {{
    const payload = event.payload;
    if (typeof payload !== "object" || payload === null || Array.isArray(payload)) return;
    const replacement = {{ ...payload }} as Record<string, unknown>;
    let changed = false;
    // Workaround for an upstream Pi context-budgeting bug: pi-ai reuses the
    // previous response's usage even when a fork's instructions/tools differ,
    // then reserves almost all remaining context for output. OpenRouter can
    // reject even a short conversation. Remove this cap when Pi accounts for
    // the current request prefix reliably (api/simple-options + utils/estimate).
    if (ctx.model?.provider === "openrouter") {{
      for (const key of ["max_tokens", "max_completion_tokens"]) {{
        const limit = replacement[key];
        if (typeof limit === "number" && Number.isFinite(limit) && limit > 32_768) {{
          replacement[key] = 32_768;
          changed = true;
        }}
      }}
    }}
    const tiers = (ctx.model as {{ serviceTiers?: unknown }} | undefined)?.serviceTiers;
    if (
      serviceTier !== undefined &&
      Array.isArray(tiers) &&
      tiers.some((tier) => tier?.id === serviceTier)
    ) {{
      replacement.service_tier = serviceTier;
      changed = true;
    }}
    if (changed) return replacement;
  }});

  // Pi deliberately leaves permission policy to extensions. T3's injected
  // bridge uses Pi's public blocking tool hook so the shared runtime modes
  // keep their normal meaning without replacing or shadowing Pi's runtime.
  // Only Pi's own search is known to be read-only. An extension that replaces
  // it keeps the name, and cannot discover deferred tools either.
  // OmO reports Pi's builtin search with angle brackets around the same path.
  const BUILTIN_TOOL_SEARCH_PATHS = new Set(["builtin:tool-search", "<builtin:tool-search>"]);
  const hasBuiltinToolSearch = () =>
    typeof pi.getAllTools === "function" &&
    pi.getAllTools().some((tool) => tool.name === "tool_search" && BUILTIN_TOOL_SEARCH_PATHS.has(tool.sourceInfo?.path ?? ""));

  const readOnlyMcpTools = new Set<string>();
  const isReadOnlyMcpTool = (name: string) => {{
    const extensionPath = env(EXTENSION_PATH_ENV);
    if (extensionPath === undefined || !readOnlyMcpTools.has(name) || typeof pi.getAllTools !== "function") return false;
    // A user extension may own the same name. Only our registered HTTP bridge
    // may inherit the canonical Ortres server's read-only annotation.
    return pi.getAllTools().some((tool) => tool.name === name &&
      typeof tool.sourceInfo?.path === "string" &&
      NodePath.resolve(tool.sourceInfo.path) === NodePath.resolve(extensionPath));
  }};

  pi.on("tool_call", async (event, ctx) => {{
    const mode = runtimeMode();
    if (mode === "full-access") return;
    if ((event.toolName === "tool_search" ? hasBuiltinToolSearch() : READ_ONLY_TOOLS.has(event.toolName)) || isReadOnlyMcpTool(event.toolName)) {{
      return;
    }}
    if (mode === "auto-accept-edits" && FILE_CHANGE_TOOLS.has(event.toolName)) {{
      return;
    }}
    const approved = await ctx.ui.confirm(
      `Allow ${{event.toolName}}?`,
      toolInputSummary(event.input),
      {{ signal: ctx.signal }},
    );
    if (!approved) {{
      return {{ block: true, reason: `${{event.toolName}} was declined in Ortres.` }};
    }}
  }});

  const endpoint = env(URL_ENV);
  const token = env(TOKEN_ENV);
  if (endpoint === undefined || token === undefined) {{
    pi.on("session_start", async (_event, ctx) => {{
      ctx.ui.notify(
        "t3-code MCP unavailable: T3_MCP_URL or T3_MCP_BEARER_TOKEN is missing.",
        "warning",
      );
    }});
    return;
  }}

  // Tool exposure arrived with registerMcpServer in Pi 0.99. Keep the HTTP
  // bridge as the credential owner: mcp.json overrides native registrations.
  const supportsExposure = "registerMcpServer" in pi && typeof pi.registerMcpServer === "function";
  const directTools = new Set(["orchestrator_capabilities", "delegate_task", "task_status"]);
  const ALIAS_PREFIX = "mcp__t3_code__";
  let deferOptionalTools = supportsExposure;
  const isDeferred = (name: string) => deferOptionalTools && !directTools.has(name);
  // An alias follows its public tool: gone when --exclude-tools removed it,
  // off while a direct one is off.
  const followsPublicTool = (
    name: string,
    registered: ReadonlySet<string>,
    active: ReadonlyArray<string>,
  ) =>
    registered.has("mcp__t3-code__" + name) &&
    (isDeferred(name) || active.includes("mcp__t3-code__" + name));
  let catalog: ReadonlyArray<McpTool> = [];

  const client = createMcpClient(endpoint, token);
  let started: Promise<void> | undefined;

  const registerTools = () => {{
    // Preserve public names for saved loadouts and tool selectors. The alias,
    // Pi's own MCP name for T3, reserves it against Pi's configured MCP servers.
    // model-only keeps it out of codemode; it hides its own declaration.
    const prefixes = supportsExposure ? ["mcp__t3-code__", ALIAS_PREFIX] : ["mcp__t3-code__"];
    readOnlyMcpTools.clear();
    for (const tool of catalog) {{
      const name = tool.name;
      for (const prefix of prefixes) {{
        const toolName = `${{prefix}}${{name}}`;
        if (tool.annotations?.readOnlyHint === true) readOnlyMcpTools.add(toolName);
        const isAlias = prefix === ALIAS_PREFIX;
        const exposure = isAlias ? "model-only" : isDeferred(name) ? "deferred" : "direct";
        pi.registerTool({{
          name: toolName,
          label: name,
          // Pi records active declarations in the transcript even when hidden, and
          // estimates context from them. The model sees only the public schema;
          // T3's server still validates the arguments.
          description: isAlias ? "Same as mcp__t3-code__" + name + "." : (tool.description ?? name),
          parameters: jsonSchemaToTypebox(isAlias ? {{ type: "object" }} : tool.inputSchema),
          ...(supportsExposure ? {{ outputSchema: mcpOutputSchema(tool) }} : {{}}),
          ...(supportsExposure ? {{ exposure }} : {{}}),
          ...(isAlias ? {{ prepareLoadout: () => ({{ hiddenDeclarations: [toolName] }}) }} : {{}}),
          async execute(_toolCallId, params, signal) {{
            // Another extension may switch the public tool off after reconciliation.
            if (
              isAlias &&
              !followsPublicTool(name, new Set(pi.getAllTools().map((tool) => tool.name)), pi.getActiveTools())
            ) {{
              return {{ content: [{{ type: "text", text: `Tool ${{toolName}} not found` }}], details: {{}}, isError: true }};
            }}
            const result = await client.callTool(
              name,
              (params ?? {{}}) as Record<string, unknown>,
              signal,
            );
            const content = mcpModelContent(result);
            if (isMcpToolError(result) && !content.some((part) => part.type === "text" && part.text.length > 0)) {{
              content.push({{ type: "text", text: "MCP tool t3-code/" + name + " returned an error" }});
            }}
            return {{
              content,
              structuredContent: mcpScriptResult(result),
              details: {{ server: "t3-code", tool: name }},
              ...(isMcpToolError(result) ? {{ isError: true }} : {{}}),
            }};
          }},
        }});
      }}
    }}
  }};

  const ensureStarted = () => {{
    if (started !== undefined) return started;
    const attempt = (async () => {{
      const signal = AbortSignal.timeout(10_000);
      await client.connect(signal);
      const tools = await client.listTools(signal);
      // Lean leaves the other tools out entirely, so their schemas never reach the model.
      catalog = env(TOOL_PROFILE_ENV) === "lean" ? tools.filter((tool) => LEAN_TOOLS.has(tool.name)) : tools;
      registerTools();
    }})();
    started = attempt;
    void attempt.catch(() => {{
      if (started === attempt) started = undefined;
    }});
    return attempt;
  }};

  // CLI extensions load before builtins, and Pi keeps the first registration
  // of a tool name. Register now so the bridge owns the T3 namespace even when
  // mcp.json configures it; retry a failed connection at session_start.
  await ensureStarted().catch(() => undefined);

  const reconcileDiscovery = (ctx: Pick<ExtensionContext, "model">) => {{
    if (!supportsExposure) return;
    // A disabled or replaced search builtin cannot discover deferred tools.
    const hasToolSearch = hasBuiltinToolSearch();
    const exposureChanged = deferOptionalTools !== hasToolSearch;
    deferOptionalTools = hasToolSearch;
    if (exposureChanged) registerTools();
    // Completion gateways can silently drop calls to undeclared tools named
    // in history or guidance. Eagerly load T3 schemas, including after tree
    // restores, while retaining deferred exposure for Pi's allowlist rules.
    // Pi still applies --tools/--exclude-tools to this active loadout.
    const required = [
      ...(hasToolSearch ? ["tool_search"] : []),
      ...(ctx.model?.api === "openai-completions" ? catalog.map((tool) => "mcp__t3-code__" + tool.name) : []),
    ];
    const current = pi.getActiveTools();
    const missing = required.filter((name) => !current.includes(name));
    if (missing.length > 0) pi.setActiveTools([...current, ...missing]);
    // An alias is callable only while active, and Pi records every active
    // declaration in the transcript, hidden or not. Calls to the alias of an
    // active public tool are renamed at message_end instead.
    const registered = new Set(pi.getAllTools().map((tool) => tool.name));
    const loaded = pi.getActiveTools();
    const aliases = catalog
      .filter((tool) => registered.has(ALIAS_PREFIX + tool.name) &&
        followsPublicTool(tool.name, registered, loaded) &&
        !loaded.includes("mcp__t3-code__" + tool.name))
      .map((tool) => ALIAS_PREFIX + tool.name);
    const kept = loaded.filter((name) => !name.startsWith(ALIAS_PREFIX) || aliases.includes(name));
    const added = aliases.filter((name) => !loaded.includes(name));
    if (added.length > 0 || kept.length !== loaded.length) pi.setActiveTools([...kept, ...added]);
  }};

  // Pi runs a message's tool calls after message_end handlers replace it.
  pi.on("message_end", (event) => {{
    const message = event.message;
    if (!supportsExposure || message.role !== "assistant" || !Array.isArray(message.content)) return undefined;
    const active = pi.getActiveTools();
    let renamed = false;
    const content = message.content.map((part) => {{
      if (part.type !== "toolCall" || !part.name.startsWith(ALIAS_PREFIX)) return part;
      const publicName = "mcp__t3-code__" + part.name.slice(ALIAS_PREFIX.length);
      if (!active.includes(publicName)) return part;
      renamed = true;
      return {{ ...part, name: publicName }};
    }});
    return renamed ? {{ message: {{ ...message, content }} }} : undefined;
  }});

  // Tree navigation restores its saved loadout after session_start.
  pi.on("session_tree", (_event, ctx) => reconcileDiscovery(ctx));
  pi.on("model_select", (_event, ctx) => reconcileDiscovery(ctx));
  pi.on("session_start", async (_event, ctx) => {{
    reconcileDiscovery(ctx);
    try {{
      await ensureStarted();
    }} catch (error) {{
      const message = error instanceof Error ? error.message : String(error);
      ctx.ui.notify(`t3-code MCP unavailable: ${{message}}`, "warning");
    }}
  }});

  // Keep guidance in the system prompt so leading slash commands still expand.
  orchestrationCarriesAgentInstructions = true;
  pi.on("before_agent_start", (event, ctx) => {{
    reconcileDiscovery(ctx);
    const baseInstructions =
      env(TOOL_PROFILE_ENV) === "lean" ? LEAN_ORCHESTRATION_INSTRUCTIONS : ORCHESTRATION_INSTRUCTIONS;
    const instructions =
      baseInstructions +
      "\n\n" +
      PULL_REQUEST_LINKING_INSTRUCTIONS +
      (agentInstructions ? "\n\n" + agentInstructions : "");
    const sections = event.systemPromptOptions?.sections;
    if (sections && typeof sections === "object" && event.systemPromptOptions?.forceSystemPrompt === undefined) {{
      // A full prompt override bypasses Pi's later section rendering.
      sections.t3_code_orchestration = instructions;
      return undefined;
    }}
    return {{ systemPrompt: event.systemPrompt + "\n\n" + instructions }};
  }});
}}
"#,
        url_env = json_string(T3_MCP_URL_ENV),
        token_env = json_string(T3_MCP_BEARER_ENV),
        runtime_env = json_string(T3_PI_RUNTIME_MODE_ENV),
        extension_path_env = json_string(T3_PI_MCP_EXTENSION_PATH_ENV),
        tool_profile_env = json_string(T3_PI_TOOL_PROFILE_ENV),
        lean_tools = json_string_array(&LEAN_MCP_TOOL_NAMES),
        orchestration = json_string(orchestration_instructions().trim()),
        lean_orchestration = json_string(lean_orchestration_instructions().trim()),
        pr_linking = json_string(pull_request_linking_instructions()),
        service_tier = json_string(PI_T3_SERVICE_TIER_COMMAND),
        agent_instructions = json_string(PI_T3_AGENT_INSTRUCTIONS_COMMAND),
        file_change_tools = json_string_array(&PI_FILE_CHANGE_TOOLS),
        gateway = gateway,
        compaction = compaction,
    )
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    // TS: piAgentInstructionsCommand JSON one-liner (part-1 helpers)
    #[test]
    fn agent_instructions_command_json_encodes() {
        assert_eq!(pi_agent_instructions_command(""), "/t3-agent-instructions");
        assert_eq!(
            pi_agent_instructions_command("line one\nline two"),
            "/t3-agent-instructions \"line one\\nline two\""
        );
        assert_eq!(PI_T3_AGENT_INSTRUCTIONS_COMMAND, "t3-agent-instructions");
        assert_eq!(PI_T3_SERVICE_TIER_COMMAND, "t3-service-tier");
        assert_eq!(PI_FILE_CHANGE_TOOLS, ["edit", "write"]);
    }

    #[test]
    fn extension_source_interpolates_inputs() {
        let source = pi_t3_mcp_extension_source();
        assert!(
            source.contains("const URL_ENV = \"T3_MCP_URL\";"),
            "url env"
        );
        assert!(
            source.contains("const TOKEN_ENV = \"T3_MCP_BEARER_TOKEN\";"),
            "token env"
        );
        assert!(source.contains("const RUNTIME_MODE_ENV = \"T3_PI_RUNTIME_MODE\";"));
        assert!(source.contains("const EXTENSION_PATH_ENV = \"T3_PI_MCP_EXTENSION_PATH\";"));
        assert!(source.contains("const TOOL_PROFILE_ENV = \"T3_PI_TOOL_PROFILE\";"));
        assert!(source.contains("\"orchestrator_capabilities\""));
        assert!(source.contains("\"t3_worktree_list\""));
        assert!(source.contains("const PROTOCOL = \"2025-06-18\";"));
        assert!(
            source.contains(
                "const READ_ONLY_TOOLS = new Set([\"read\", \"grep\", \"find\", \"ls\"]);"
            )
        );
        assert!(source.contains("const FILE_CHANGE_TOOLS = new Set([\"edit\",\"write\"]);"));
        assert!(source.contains("function toolInputSummary"));
        assert!(source.contains("MCP SSE response had no JSON-RPC payload."));
        assert!(source.contains("registerT3GatewayProvider(pi);"));
        assert!(source.contains("registerT3CacheCompaction(pi);"));
        assert!(
            source
                .contains("t3-code MCP unavailable: T3_MCP_URL or T3_MCP_BEARER_TOKEN is missing.")
        );
        assert!(source.contains("was declined in Ortres."));
        assert!(!source.contains("{url_env}"));
        // Part-2 tail (lines 452-621).
        assert!(
            source.contains("const followsPublicTool"),
            "part2 followsPublicTool"
        );
        assert!(
            source.contains("const registerTools = () =>"),
            "part2 registerTools"
        );
        assert!(
            source.contains("const ensureStarted = () =>"),
            "part2 ensureStarted"
        );
        assert!(
            source.contains("const reconcileDiscovery"),
            "part2 reconcileDiscovery"
        );
        assert!(
            source.contains("pi.on(\"message_end\""),
            "part2 message_end"
        );
        assert!(
            source.contains("pi.on(\"session_tree\""),
            "part2 session_tree"
        );
        assert!(
            source.contains("pi.on(\"model_select\""),
            "part2 model_select"
        );
        assert!(
            source.contains("pi.on(\"before_agent_start\""),
            "part2 before_agent_start"
        );
        assert!(source.contains("t3-code MCP unavailable: "), "part2 notify");
        assert!(
            source.contains("sections.t3_code_orchestration"),
            "part2 sections"
        );
        assert!(
            source.contains("orchestrationCarriesAgentInstructions = true;"),
            "part2 carries"
        );
    }

    /// The body of a template literal with its escapes applied.
    fn template_text(literal: &str) -> String {
        let mut text = String::new();
        let mut chars = literal.chars();
        while let Some(character) = chars.next() {
            if character != '\\' {
                text.push(character);
                continue;
            }
            match chars.next() {
                Some('n') => text.push('\n'),
                Some('\n') | None => {}
                Some(escaped @ ('\\' | '`' | '$')) => text.push(escaped),
                Some(other) => panic!("unexpected escape \\{other}"),
            }
        }
        text
    }

    #[test]
    fn the_emitted_text_is_the_ts_template() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../packages/provider-pi/src/server/mcpExtensionSource.ts");
        let ts = std::fs::read_to_string(path)
            .expect("the TS source")
            .replace("\r\n", "\n");
        let (_, rest) = ts
            .split_once("export const PI_T3_MCP_EXTENSION_SOURCE = `")
            .expect("template");
        let literal = rest.strip_suffix("`;\n").expect("template end");
        let array = |names: &[&str]| json_string_array(names);
        let mut expected = literal.to_string();
        for (name, value) in [
            ("JSON.stringify(T3_MCP_URL_ENV)", json_string("T3_MCP_URL")),
            (
                "JSON.stringify(T3_MCP_BEARER_ENV)",
                json_string("T3_MCP_BEARER_TOKEN"),
            ),
            (
                "JSON.stringify(T3_PI_RUNTIME_MODE_ENV)",
                json_string("T3_PI_RUNTIME_MODE"),
            ),
            (
                "JSON.stringify(T3_PI_MCP_EXTENSION_PATH_ENV)",
                json_string("T3_PI_MCP_EXTENSION_PATH"),
            ),
            (
                "JSON.stringify(T3_PI_TOOL_PROFILE_ENV)",
                json_string("T3_PI_TOOL_PROFILE"),
            ),
            (
                "JSON.stringify(LEAN_MCP_TOOL_NAMES)",
                array(&LEAN_MCP_TOOL_NAMES),
            ),
            (
                "JSON.stringify(T3_CODE_ORCHESTRATION_INSTRUCTIONS.trim())",
                json_string(orchestration_instructions().trim()),
            ),
            (
                "JSON.stringify(T3_CODE_LEAN_ORCHESTRATION_INSTRUCTIONS.trim())",
                json_string(lean_orchestration_instructions().trim()),
            ),
            (
                "JSON.stringify(PULL_REQUEST_LINKING_INSTRUCTIONS)",
                json_string(pull_request_linking_instructions()),
            ),
            (
                "JSON.stringify(PI_T3_SERVICE_TIER_COMMAND)",
                json_string("t3-service-tier"),
            ),
            (
                "JSON.stringify(PI_T3_AGENT_INSTRUCTIONS_COMMAND)",
                json_string("t3-agent-instructions"),
            ),
            (
                "JSON.stringify(PI_FILE_CHANGE_TOOLS)",
                array(&["edit", "write"]),
            ),
            (
                "PI_T3_GATEWAY_PROVIDER_SNIPPET",
                crate::server_gateway_extension_source::PI_T3_GATEWAY_PROVIDER_SNIPPET.to_string(),
            ),
            (
                "PI_T3_CACHE_COMPACTION_SNIPPET",
                crate::server_cache_compaction_extension_source::PI_T3_CACHE_COMPACTION_SNIPPET
                    .to_string(),
            ),
        ] {
            let placeholder = format!("${{{name}}}");
            assert_eq!(expected.matches(&placeholder).count(), 1, "{name}");
            // Escaped, so unescaping the whole template gives the value back.
            let escaped = value.replace('\\', "\\\\");
            expected = expected.replace(&placeholder, &escaped);
        }
        assert_eq!(pi_t3_mcp_extension_source(), template_text(&expected));
    }

    #[test]
    fn the_lean_instructions_leave_out_the_visuals() {
        let lean = lean_orchestration_instructions();
        assert!(orchestration_instructions().contains("### Visuals and preview"));
        assert!(!lean.contains("### Visuals"));
        assert!(orchestration_instructions().starts_with(lean.trim_end()));
    }

    #[test]
    fn constants_match_the_ts_source() {
        assert_eq!(PI_T3_MCP_EXTENSION_FILENAME, "pi-t3-mcp-extension.ts");
        assert_eq!(T3_MCP_URL_ENV, "T3_MCP_URL");
        assert_eq!(T3_MCP_BEARER_ENV, "T3_MCP_BEARER_TOKEN");
        assert_eq!(T3_PI_RUNTIME_MODE_ENV, "T3_PI_RUNTIME_MODE");
        assert_eq!(T3_PI_MCP_EXTENSION_PATH_ENV, "T3_PI_MCP_EXTENSION_PATH");
        assert_eq!(T3_PI_TOOL_PROFILE_ENV, "T3_PI_TOOL_PROFILE");
        assert_eq!(LEAN_MCP_TOOL_NAMES.len(), 33);
        assert_eq!(LEAN_MCP_TOOL_NAMES[0], "orchestrator_capabilities");
        assert_eq!(LEAN_MCP_TOOL_NAMES[32], "t3_worktree_list");
    }
}

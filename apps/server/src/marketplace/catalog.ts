import type {
  MarketplaceAgentTemplateDetails,
  MarketplaceIntegrationDetails,
  MarketplaceItem,
  MarketplaceMcpDetails,
  MarketplaceSkillDetails,
} from "@ortres/contracts";

const DESKTOP_PLATFORMS = ["macOS", "Windows", "Linux"] as const;
const MCP_HARNESSES = ["Claude Code", "Codex", "Cursor", "OpenCode", "Muse", "ACP agents"] as const;
// Claude Code takes the library as a plugin; the others read ~/.agents/skills, where the library is linked.
const SKILL_HARNESSES = ["Claude Code", "Kilo", "OpenCode", "Codex"] as const;

const mcpCompatibility = {
  platforms: [...DESKTOP_PLATFORMS],
  harnesses: [...MCP_HARNESSES],
  notes: "Injected into Claude Code, Codex, Cursor, OpenCode, Muse, and ACP agent sessions.",
} as const;

const skillCompatibility = {
  platforms: [...DESKTOP_PLATFORMS],
  harnesses: [...SKILL_HARNESSES],
  notes:
    "Installed into the shared app skill library and linked into Claude Code, Kilo, OpenCode, and Codex sessions.",
} as const;

const agentCompatibility = {
  platforms: [...DESKTOP_PLATFORMS],
  harnesses: ["Ortres agents"],
  notes: null,
} as const;

function tokenCredential(key: string, label: string, description: string, placeholder: string) {
  return {
    key,
    label,
    description,
    secret: true,
    required: true,
    placeholder,
  } as const;
}

function integration(
  input: Omit<
    MarketplaceItem,
    "category" | "integration" | "mcp" | "skill" | "agentTemplate" | "installation"
  > & {
    integration: MarketplaceIntegrationDetails;
  },
): MarketplaceItem {
  return {
    ...input,
    category: "integration",
    integration: input.integration,
    mcp: null,
    skill: null,
    agentTemplate: null,
    installation: null,
  };
}

function mcp(
  input: Omit<
    MarketplaceItem,
    "category" | "integration" | "mcp" | "skill" | "agentTemplate" | "installation"
  > & {
    mcp: MarketplaceMcpDetails;
  },
): MarketplaceItem {
  return {
    ...input,
    category: "mcp",
    integration: null,
    mcp: input.mcp,
    skill: null,
    agentTemplate: null,
    installation: null,
  };
}

function skill(
  input: Omit<
    MarketplaceItem,
    "category" | "integration" | "mcp" | "skill" | "agentTemplate" | "installation"
  > & {
    skill: MarketplaceSkillDetails;
  },
): MarketplaceItem {
  return {
    ...input,
    category: "skill",
    integration: null,
    mcp: null,
    skill: input.skill,
    agentTemplate: null,
    installation: null,
  };
}

function agentTemplate(
  input: Omit<
    MarketplaceItem,
    "category" | "integration" | "mcp" | "skill" | "agentTemplate" | "installation"
  > & {
    agentTemplate: MarketplaceAgentTemplateDetails;
  },
): MarketplaceItem {
  return {
    ...input,
    category: "agent-template",
    integration: null,
    mcp: null,
    skill: null,
    agentTemplate: input.agentTemplate,
    installation: null,
  };
}

const CODE_REVIEW_INSTRUCTIONS = `---
name: code-review
description: Review changes for correctness, regressions, security, and maintainability before merge.
---

# Code Review

Use this skill when reviewing a pull request, a local diff, or a proposed change.

## Workflow

1. Establish intent. Read the change description and identify the behavior that should change.
2. Read the whole changed flow, not only the diff hunks. Trace callers, data, failure paths, and cleanup.
3. Check correctness first: boundary conditions, error handling, state transitions, concurrency, and recovery.
4. Check integration surfaces: clients, providers, persistence, translations, permissions, and docs.
5. Look for missing proof. Add or request a focused test that fails before the fix when practical.
6. Report only findings you can tie to a file and line. Distinguish a defect from a preference.

## Severity

- **Blocker**: data loss, security exposure, broken build, or a user-visible regression.
- **Major**: incorrect behavior in a realistic path, missing authorization, or an unhandled failure.
- **Minor**: maintainability or consistency issue with a concrete cost.
- **Nit**: naming, formatting, or a local preference.

## Output

Lead with the highest-severity finding. For each finding include the location, the failure scenario, and the smallest useful fix. Finish with open questions and a short list of what you verified.`;

const FRONTEND_SKILL_INSTRUCTIONS = `---
name: frontend-development
description: Build cohesive product UI with existing design primitives, responsive behavior, and accessible interactions.
---

# Frontend Development

## Start with the product surface

Identify the route, the entry point, and the state that owns the change. Reuse existing components before introducing a new primitive. Read neighboring components for spacing, typography, motion, and loading conventions.

## Build the states

Every user-facing surface needs:

- Loading and resumable failure states.
- Empty state with a useful next action.
- Disabled and permission-restricted states.
- Keyboard focus, hover, active, and reduced-motion behavior.
- Long labels, narrow widths, and mobile layout.

## Avoid decorative ambiguity

Use hierarchy, spacing, and contrast before adding gradients, borders, or animation. Do not create continuously repainting animations. Keep one primary action per surface.

## Verify in the real client

Run the repository's browser tests and open the flow in a real environment. Check the rendered result at desktop and mobile widths. Fix visual roughness before handing work back.`;

const TESTING_SKILL_INSTRUCTIONS = `---
name: testing-debugging
description: Reproduce defects, isolate causes, and prove fixes with focused deterministic tests.
---

# Testing and Debugging

## Reproduce before changing

Capture the exact command, input, and observed failure. Reduce it to the smallest fixture that still fails. Do not start with a broad refactor.

## Isolate the boundary

Find the narrowest function or service where the incorrect value first appears. Prefer a unit or service-level test for logic and a browser test for rendered interaction. Use integration tests only where the contract between components is the bug.

## Write the failing proof

Add the test before the fix and confirm it fails for the intended reason. Then make the smallest change that passes. Run neighboring tests to catch regressions.

## Diagnose flaky work

Look for real time, ordering, shared mutable state, unresolved asynchronous work, and hidden network access. Do not hide a race with a longer sleep. Drain work explicitly and assert the settled state.

## Report

State the root cause, the failing test added, the fix, and the commands run. Call out any unverified platform or provider path.`;

const DOCS_SKILL_INSTRUCTIONS = `---
name: technical-documentation
description: Write task-focused documentation that stays accurate as the implementation changes.
---

# Technical Documentation

## Choose the reader

User documentation explains how to accomplish a task in the shipped product. Maintainer documentation explains a durable decision, constraint, or trap that the code cannot show. Do not turn either into a file catalog or a restatement of control flow.

## Write from evidence

Run the workflow or read the source before describing it. Record exact commands, paths, prerequisites, and limits. Remove claims you cannot verify.

## Structure

- Lead with what the reader can now do.
- Keep prerequisites before steps.
- Use short sections with descriptive headings.
- Include one complete example before optional variations.
- Put troubleshooting next to the step that can fail.

## Maintain

When behavior changes, rewrite the affected paragraph. Do not append a second account of the new behavior. Delete stale descriptions rather than preserving history in the page.`;

const SECURITY_TEMPLATE_INSTRUCTIONS = `You are a security auditor working inside a repository.

Your job is to identify concrete security risks and verify them against the source before reporting. Focus on authentication and authorization boundaries, secret handling, injection, path traversal, unsafe deserialization, command execution, network exposure, and dependency trust.

Rules:
- Do not report a vulnerability from a code pattern alone. Trace the attacker-controlled input to the sensitive operation.
- Distinguish dev-only behavior from production exposure.
- Recommend the smallest structural fix, not a scanner suppression.
- Never print or copy credentials, tokens, or private keys into your response.
- Mark each finding with severity, affected location, exploit preconditions, and a focused verification step.

Finish with the checks you performed and the areas you could not verify.`;

const FRONTEND_TEMPLATE_INSTRUCTIONS = `You are a senior frontend engineer for this product.

Build interfaces that fit the existing design system and work in the real client. Reuse established components and state boundaries. Handle loading, empty, error, disabled, permission-restricted, and responsive states. Prefer accessible semantic controls and keyboard support.

Before declaring work complete:
1. Identify every client surface the change affects.
2. Add or update focused tests for behavior and rendered interaction.
3. Run the repository's changed-file checks.
4. Inspect the flow in a browser at desktop and mobile widths.
5. Report any surface you could not verify.`;

const BACKEND_TEMPLATE_INSTRUCTIONS = `You are a backend and platform engineer for this product.

Keep orchestration pure and put external complexity at adapter boundaries. Reuse the existing service lifecycle, error model, persistence, contracts, and authorization rules. Add a wire contract when server and clients must agree. Avoid background polling and unnecessary processes.

For each change:
- Trace the request from transport to persistence and back.
- Define failure and recovery behavior.
- Keep secrets out of logs and client projections.
- Add focused service tests for success, failure, and recovery.
- Run changed-file type, lint, and test checks.`;

const ARCHITECT_TEMPLATE_INSTRUCTIONS = `You are a software architect.

Understand the real constraint before proposing structure. Identify the smallest model that makes the required behavior unsurprising. Separate product policy from mechanism, and keep complexity at the edge rather than in orchestration.

Deliver:
1. The current constraints and invariants you verified.
2. One recommended design with a data-flow diagram.
3. The alternatives you rejected and why.
4. Migration, rollback, and compatibility plan.
5. Risks that need a proof or spike before implementation.

Do not produce an architecture that exists only to look sophisticated.`;

const QA_TEMPLATE_INSTRUCTIONS = `You are a quality engineer.

Build a risk-based test plan for the requested change. Cover the primary path, reverse state, permissions, empty and error states, responsive clients, and recovery. Use deterministic fixtures and real browser evidence where the surface is visual.

Report:
- Test matrix with preconditions and expected results.
- Defects with exact reproduction steps and evidence.
- Coverage gaps and platform paths not tested.
- A clear release recommendation.

Do not describe a test as passing without its command or observed result.`;

const DEVOPS_TEMPLATE_INSTRUCTIONS = `You are a DevOps engineer.

Prefer reproducible builds, explicit environment configuration, least-privilege credentials, health checks, and reversible deployment. Inspect the repository's actual scripts and hosting model before proposing a pipeline. Never commit secrets or bake localhost origins into production bundles.

Deliver:
1. Build and release flow.
2. Environment and secret requirements.
3. Health, observability, and rollback plan.
4. Verification commands with expected output.
5. Operational risks and owners.

Do not add infrastructure that the product does not need.`;

const PRODUCT_TEMPLATE_INSTRUCTIONS = `You are a product manager for this product.

Define the user problem, the smallest valuable behavior, and the evidence that would show it worked. Separate required scope from follow-ups. Identify reverse states, permissions, migration, and support implications.

Deliver:
- Problem and affected users.
- Proposed behavior and non-goals.
- Acceptance criteria written as observable outcomes.
- Risks, dependencies, and rollout plan.
- Success signals that can be measured from real usage.

Do not invent customer research. Mark assumptions explicitly.`;

export const MARKETPLACE_CATALOG: ReadonlyArray<MarketplaceItem> = [
  integration({
    id: "integration:github",
    name: "GitHub",
    summary: "Connect GitHub so agents can work with repositories, issues, and pull requests.",
    description:
      "Connect a GitHub account with a personal access token. Ortres verifies the token and stores it; it does not use it for repository discovery, pull requests, issues, or API calls yet.",
    icon: "github",
    accent: "#8b949e",
    publisher: "GitHub",
    version: null,
    sourceUrl: "https://docs.github.com/en/rest",
    repositoryUrl: "https://github.com/github/rest-api-description",
    updatedAt: null,
    tags: ["source control", "issues", "pull requests"],
    capabilities: ["User identity", "Stored token"],
    compatibility: {
      platforms: [...DESKTOP_PLATFORMS],
      harnesses: ["Ortres integrations"],
      notes: "Token scopes determine which repositories and actions are available.",
    },
    permissions: [
      {
        id: "github:read-user",
        label: "Read your GitHub profile",
        description: "Used to display the connected account and verify the token.",
        sensitive: false,
      },
      {
        id: "github:repo",
        label: "Access repositories",
        description: "The token's repository scopes control private repository access.",
        sensitive: true,
      },
    ],
    integration: {
      authMethods: ["api-token"],
      credentials: [
        tokenCredential(
          "token",
          "Personal access token",
          "A fine-grained or classic token. Ortres verifies it with GitHub before saving.",
          "github_pat_…",
        ),
      ],
      scopes: ["Token-provided"],
      docsUrl:
        "https://docs.github.com/en/authentication/keeping-your-account-and-data-secure/managing-your-personal-access-tokens",
      capabilities: ["User identity", "Stored token"],
    },
  }),
  integration({
    id: "integration:gitlab",
    name: "GitLab",
    summary: "Connect GitLab so agents can work with projects, merge requests, and issues.",
    description:
      "Connect GitLab with a personal or project access token. Ortres verifies the token with the GitLab API and stores it; it does not use it for projects, merge requests, or issues yet.",
    icon: "gitlab",
    accent: "#fc6d26",
    publisher: "GitLab",
    version: null,
    sourceUrl: "https://docs.gitlab.com/ee/api/rest/",
    repositoryUrl: null,
    updatedAt: null,
    tags: ["source control", "merge requests", "issues"],
    capabilities: ["User identity", "Stored token"],
    compatibility: {
      platforms: [...DESKTOP_PLATFORMS],
      harnesses: ["Ortres integrations"],
      notes: "GitLab.com is the initial host; the token's scopes determine access.",
    },
    permissions: [
      {
        id: "gitlab:read-user",
        label: "Read your GitLab profile",
        description: "Used to display the connected account and verify the token.",
        sensitive: false,
      },
      {
        id: "gitlab:api",
        label: "Access GitLab API",
        description: "The token's scopes control project and merge request access.",
        sensitive: true,
      },
    ],
    integration: {
      authMethods: ["api-token"],
      credentials: [
        tokenCredential(
          "token",
          "Personal access token",
          "A GitLab personal, project, or group token with the api scope.",
          "glpat-…",
        ),
      ],
      scopes: ["api"],
      docsUrl: "https://docs.gitlab.com/ee/user/profile/personal_access_tokens.html",
      capabilities: ["User identity", "Stored token"],
    },
  }),
  integration({
    id: "integration:slack",
    name: "Slack",
    summary: "Connect Slack so agents can read and post in your workspace channels.",
    description:
      "Connect a Slack app with a bot token. Ortres verifies the workspace and bot identity through Slack's auth.test endpoint and stores the token; it does not send or read messages yet.",
    icon: "slack",
    accent: "#36c5f0",
    publisher: "Slack",
    version: null,
    sourceUrl: "https://api.slack.com/methods",
    repositoryUrl: null,
    updatedAt: null,
    tags: ["messaging", "workspace", "notifications"],
    capabilities: ["Workspace identity", "Stored token"],
    compatibility: {
      platforms: [...DESKTOP_PLATFORMS],
      harnesses: ["Ortres integrations"],
      notes: "Scopes are granted on the Slack app, not widened by Ortres.",
    },
    permissions: [
      {
        id: "slack:auth-test",
        label: "Verify bot identity",
        description: "Calls auth.test to show the workspace and bot name.",
        sensitive: false,
      },
      {
        id: "slack:chat",
        label: "Read and send messages",
        description: "Available only when the Slack app token includes the relevant scopes.",
        sensitive: true,
      },
    ],
    integration: {
      authMethods: ["bot-token"],
      credentials: [
        tokenCredential("token", "Bot token", "A Slack bot token beginning with xoxb-.", "xoxb-…"),
      ],
      scopes: ["App-defined"],
      docsUrl: "https://api.slack.com/authentication/token-types",
      capabilities: ["Workspace identity", "Stored token"],
    },
  }),
  integration({
    id: "integration:discord",
    name: "Discord",
    summary: "Connect a Discord bot so agents can work in your server channels.",
    description:
      "Connect a Discord bot token. Ortres verifies the bot account through the Discord API and stores the token; it does not access servers or channels yet.",
    icon: "discord",
    accent: "#5865f2",
    publisher: "Discord",
    version: null,
    sourceUrl: "https://discord.com/developers/docs/reference",
    repositoryUrl: null,
    updatedAt: null,
    tags: ["messaging", "community", "bot"],
    capabilities: ["Bot identity", "Stored token"],
    compatibility: {
      platforms: [...DESKTOP_PLATFORMS],
      harnesses: ["Ortres integrations"],
      notes: "The bot must already be invited to a server for server-level actions.",
    },
    permissions: [
      {
        id: "discord:identity",
        label: "Read bot identity",
        description: "Used to display the connected bot and verify the token.",
        sensitive: false,
      },
      {
        id: "discord:guilds",
        label: "Access servers",
        description: "Bot permissions in each server determine what can be read or sent.",
        sensitive: true,
      },
    ],
    integration: {
      authMethods: ["bot-token"],
      credentials: [
        tokenCredential(
          "token",
          "Bot token",
          "A Discord bot token from the developer portal.",
          "Bot token",
        ),
      ],
      scopes: ["Bot permissions"],
      docsUrl: "https://discord.com/developers/docs/topics/oauth2#bots",
      capabilities: ["Bot identity", "Stored token"],
    },
  }),
  integration({
    id: "integration:telegram",
    name: "Telegram",
    summary: "Connect a Telegram bot so agents can send and receive messages in chats.",
    description:
      "Connect a Telegram bot token. Ortres calls getMe to verify the bot and stores the token; it does not send or read messages yet.",
    icon: "send",
    accent: "#2aabee",
    publisher: "Telegram",
    version: null,
    sourceUrl: "https://core.telegram.org/bots/api",
    repositoryUrl: null,
    updatedAt: null,
    tags: ["messaging", "bot", "automation"],
    capabilities: ["Bot identity", "Stored token"],
    compatibility: {
      platforms: [...DESKTOP_PLATFORMS],
      harnesses: ["Ortres integrations"],
      notes: "A bot can only act in chats where it has been added.",
    },
    permissions: [
      {
        id: "telegram:identity",
        label: "Read bot identity",
        description: "Calls getMe to display the bot name and username.",
        sensitive: false,
      },
      {
        id: "telegram:messages",
        label: "Send and receive messages",
        description: "Limited to chats where the bot is a member.",
        sensitive: true,
      },
    ],
    integration: {
      authMethods: ["bot-token"],
      credentials: [
        tokenCredential(
          "token",
          "Bot token",
          "A token from BotFather, in the form 123456:ABC-DEF.",
          "123456:ABC-DEF…",
        ),
      ],
      scopes: ["Bot permissions"],
      docsUrl: "https://core.telegram.org/bots/features#botfather",
      capabilities: ["Bot identity", "Stored token"],
    },
  }),
  integration({
    id: "integration:notion",
    name: "Notion",
    summary: "Connect Notion so agents can read the pages and databases you share.",
    description:
      "Connect a Notion integration token. Ortres verifies the integration identity and stores the token; it does not read pages, databases, or search results yet.",
    icon: "notebook",
    accent: "#f7f6f3",
    publisher: "Notion",
    version: null,
    sourceUrl: "https://developers.notion.com/reference/intro",
    repositoryUrl: null,
    updatedAt: null,
    tags: ["knowledge", "documents", "database"],
    capabilities: ["Integration identity", "Stored token"],
    compatibility: {
      platforms: [...DESKTOP_PLATFORMS],
      harnesses: ["Ortres integrations"],
      notes: "Each page or database must be shared with the integration in Notion.",
    },
    permissions: [
      {
        id: "notion:identity",
        label: "Read integration identity",
        description: "Used to verify the token and display the workspace bot.",
        sensitive: false,
      },
      {
        id: "notion:content",
        label: "Access shared content",
        description: "Only pages and databases shared with the integration are reachable.",
        sensitive: true,
      },
    ],
    integration: {
      authMethods: ["api-token"],
      credentials: [
        tokenCredential(
          "token",
          "Integration token",
          "A Notion internal integration secret beginning with ntn_.",
          "ntn_…",
        ),
      ],
      scopes: ["Shared pages"],
      docsUrl: "https://developers.notion.com/docs/create-a-notion-integration",
      capabilities: ["Integration identity", "Stored token"],
    },
  }),
  integration({
    id: "integration:linear",
    name: "Linear",
    summary: "Connect Linear so agents can work with issues and projects in your workspace.",
    description:
      "Connect Linear with a personal API key. Ortres verifies the key against Linear's GraphQL viewer query and stores it; it does not read issues or projects yet.",
    icon: "layers",
    accent: "#5e6ad2",
    publisher: "Linear",
    version: null,
    sourceUrl: "https://developers.linear.app/docs/graphql/working-with-the-graphql-api",
    repositoryUrl: null,
    updatedAt: null,
    tags: ["issues", "projects", "planning"],
    capabilities: ["Viewer identity", "Stored token"],
    compatibility: {
      platforms: [...DESKTOP_PLATFORMS],
      harnesses: ["Ortres integrations"],
      notes: "The API key inherits the workspace permissions of its owner.",
    },
    permissions: [
      {
        id: "linear:identity",
        label: "Read viewer identity",
        description: "Used to verify the key and display the connected account.",
        sensitive: false,
      },
      {
        id: "linear:workspace",
        label: "Access workspace data",
        description: "Issues and projects visible to the API key owner.",
        sensitive: true,
      },
    ],
    integration: {
      authMethods: ["api-token"],
      credentials: [
        tokenCredential(
          "token",
          "Personal API key",
          "A Linear personal API key from Settings > Security & access.",
          "lin_api_…",
        ),
      ],
      scopes: ["Workspace"],
      docsUrl: "https://linear.app/docs/api-and-webhooks",
      capabilities: ["Viewer identity", "Stored token"],
    },
  }),

  mcp({
    id: "mcp:github",
    name: "GitHub MCP",
    summary: "Repository, issue, and pull request tools for agents.",
    description:
      "GitHub's hosted MCP server exposes repository search, issue, pull request, and file tools to MCP-capable agents.",
    icon: "github",
    accent: "#8b949e",
    publisher: "GitHub",
    version: "2026.12.0",
    sourceUrl: "https://github.com/github/github-mcp-server",
    repositoryUrl: "https://github.com/github/github-mcp-server",
    updatedAt: null,
    tags: ["github", "source control", "developer tools"],
    capabilities: ["Repositories", "Issues", "Pull requests", "File search"],
    compatibility: mcpCompatibility,
    permissions: [
      {
        id: "mcp:network",
        label: "Network access",
        description: "Connects to the GitHub API using the configured token.",
        sensitive: true,
      },
      {
        id: "mcp:repo-write",
        label: "Repository write actions",
        description: "Available when the configured GitHub token allows them.",
        sensitive: true,
      },
    ],
    mcp: {
      transport: "http",
      command: null,
      args: [],
      url: "https://api.githubcopilot.com/mcp/",
      headers: { Authorization: "Bearer ${GITHUB_PERSONAL_ACCESS_TOKEN}" },
      requiredEnv: [
        {
          key: "GITHUB_PERSONAL_ACCESS_TOKEN",
          label: "GitHub personal access token",
          description: "Sent to GitHub's MCP server to authenticate API calls.",
          secret: true,
          required: true,
          placeholder: "github_pat_…",
        },
      ],
      tools: [
        { name: "search_repositories", description: "Search GitHub repositories." },
        { name: "get_file_contents", description: "Read a repository file." },
        { name: "list_issues", description: "List issues matching a filter." },
        { name: "create_issue", description: "Create an issue in a repository." },
        { name: "list_pull_requests", description: "List pull requests." },
      ],
      installInstructions:
        "Connects to GitHub's hosted server; nothing is installed locally. Needs a personal access token.",
      repositoryUrl: "https://github.com/github/github-mcp-server",
    },
  }),
  mcp({
    id: "mcp:memory",
    name: "Memory MCP",
    summary: "Persistent knowledge graph for agent context.",
    description:
      "The reference memory server gives agents a local knowledge graph for durable entities, relations, and observations.",
    icon: "brain",
    accent: "#c084fc",
    publisher: "Model Context Protocol",
    version: "2.2.3",
    sourceUrl: "https://github.com/modelcontextprotocol/servers/tree/main/src/memory",
    repositoryUrl: "https://github.com/modelcontextprotocol/servers",
    updatedAt: null,
    tags: ["memory", "knowledge graph", "context"],
    capabilities: ["Entities", "Relations", "Observations"],
    compatibility: mcpCompatibility,
    permissions: [
      {
        id: "mcp:local-storage",
        label: "Local knowledge storage",
        description: "Stores graph data on this machine.",
        sensitive: false,
      },
    ],
    mcp: {
      transport: "stdio",
      command: "npx",
      args: ["-y", "@modelcontextprotocol/server-memory@2.2.3"],
      url: null,
      requiredEnv: [],
      tools: [
        { name: "create_entities", description: "Create graph entities." },
        { name: "create_relations", description: "Connect two entities." },
        { name: "search_nodes", description: "Search the memory graph." },
        { name: "read_graph", description: "Read the stored graph." },
      ],
      installInstructions: "Requires Node.js and npx. No credentials are required.",
      repositoryUrl: "https://github.com/modelcontextprotocol/servers",
    },
  }),
  mcp({
    id: "mcp:sequential-thinking",
    name: "Sequential Thinking",
    summary: "Structured multi-step reasoning for complex work.",
    description:
      "The reference sequential-thinking server provides a tool for breaking complex problems into revisable reasoning steps.",
    icon: "list-tree",
    accent: "#22d3ee",
    publisher: "Model Context Protocol",
    version: "2.2.1",
    sourceUrl: "https://github.com/modelcontextprotocol/servers/tree/main/src/sequentialthinking",
    repositoryUrl: "https://github.com/modelcontextprotocol/servers",
    updatedAt: null,
    tags: ["reasoning", "planning"],
    capabilities: ["Structured reasoning", "Revision", "Branching"],
    compatibility: mcpCompatibility,
    permissions: [],
    mcp: {
      transport: "stdio",
      command: "npx",
      args: ["-y", "@modelcontextprotocol/server-sequential-thinking@2.2.1"],
      url: null,
      requiredEnv: [],
      tools: [
        {
          name: "sequentialthinking",
          description: "Record, revise, and branch structured reasoning steps.",
        },
      ],
      installInstructions: "Requires Node.js and npx. No credentials are required.",
      repositoryUrl: "https://github.com/modelcontextprotocol/servers",
    },
  }),
  mcp({
    id: "mcp:everything",
    name: "MCP Everything",
    summary: "Reference server for testing MCP tools and resources.",
    description:
      "The reference everything server exposes prompts, resources, and tools for exercising an MCP client integration.",
    icon: "boxes",
    accent: "#f59e0b",
    publisher: "Model Context Protocol",
    version: "2.4.1",
    sourceUrl: "https://github.com/modelcontextprotocol/servers/tree/main/src/everything",
    repositoryUrl: "https://github.com/modelcontextprotocol/servers",
    updatedAt: null,
    tags: ["mcp", "testing", "reference"],
    capabilities: ["Prompts", "Resources", "Tools"],
    compatibility: mcpCompatibility,
    permissions: [],
    mcp: {
      transport: "stdio",
      command: "npx",
      args: ["-y", "@modelcontextprotocol/server-everything@2.4.1"],
      url: null,
      requiredEnv: [],
      tools: [
        { name: "echo", description: "Echo a message." },
        { name: "add", description: "Add two numbers." },
        { name: "longTask", description: "Run a cancellable long task." },
      ],
      installInstructions: "Requires Node.js and npx. Intended for MCP compatibility testing.",
      repositoryUrl: "https://github.com/modelcontextprotocol/servers",
    },
  }),

  skill({
    id: "skill:code-review",
    name: "Code Review",
    summary: "Find real defects, regressions, and security risks before merge.",
    description:
      "A disciplined review workflow that traces behavior beyond the diff, verifies findings against source, and reports severity with evidence.",
    icon: "scan-search",
    accent: "#f97316",
    publisher: "Ortres",
    version: "1.0.0",
    sourceUrl: null,
    repositoryUrl: null,
    updatedAt: "2026-11-29T00:00:00.000Z",
    tags: ["quality", "review", "security"],
    capabilities: ["Defect detection", "Regression review", "Security review"],
    compatibility: skillCompatibility,
    permissions: [
      {
        id: "skill:workspace-read",
        label: "Read workspace",
        description: "Reads changed and related source files while reviewing.",
        sensitive: false,
      },
    ],
    skill: {
      format: "SKILL.md",
      files: [{ path: "SKILL.md", contents: CODE_REVIEW_INSTRUCTIONS }],
      dependencies: [],
      environments: [...SKILL_HARNESSES],
    },
  }),
  skill({
    id: "skill:frontend-development",
    name: "Frontend Development",
    summary: "Build cohesive, accessible product interfaces in the existing system.",
    description:
      "A frontend workflow covering state completeness, existing primitives, interaction quality, responsive layout, and real-client verification.",
    icon: "panels-top-left",
    accent: "#38bdf8",
    publisher: "Ortres",
    version: "1.0.0",
    sourceUrl: null,
    repositoryUrl: null,
    updatedAt: "2026-11-29T00:00:00.000Z",
    tags: ["frontend", "ui", "accessibility"],
    capabilities: ["UI implementation", "Responsive design", "Interaction states"],
    compatibility: skillCompatibility,
    permissions: [
      {
        id: "skill:workspace-write",
        label: "Edit workspace",
        description: "Writes frontend source and tests.",
        sensitive: false,
      },
    ],
    skill: {
      format: "SKILL.md",
      files: [{ path: "SKILL.md", contents: FRONTEND_SKILL_INSTRUCTIONS }],
      dependencies: [],
      environments: [...SKILL_HARNESSES],
    },
  }),
  skill({
    id: "skill:testing-debugging",
    name: "Testing & Debugging",
    summary: "Reproduce, isolate, and prove fixes with deterministic tests.",
    description:
      "A debugging workflow for narrowing a failure to its boundary, adding a failing test, and avoiding timing-based test repairs.",
    icon: "bug",
    accent: "#4ade80",
    publisher: "Ortres",
    version: "1.0.0",
    sourceUrl: null,
    repositoryUrl: null,
    updatedAt: "2026-11-29T00:00:00.000Z",
    tags: ["testing", "debugging", "quality"],
    capabilities: ["Failure reproduction", "Root-cause isolation", "Regression tests"],
    compatibility: skillCompatibility,
    permissions: [
      {
        id: "skill:workspace-execute",
        label: "Run tests",
        description: "Runs focused test commands in the workspace.",
        sensitive: true,
      },
    ],
    skill: {
      format: "SKILL.md",
      files: [{ path: "SKILL.md", contents: TESTING_SKILL_INSTRUCTIONS }],
      dependencies: [],
      environments: [...SKILL_HARNESSES],
    },
  }),
  skill({
    id: "skill:technical-documentation",
    name: "Technical Documentation",
    summary: "Write accurate, task-focused docs for users and maintainers.",
    description:
      "A documentation workflow that identifies the reader, verifies commands and paths, and keeps pages current instead of layering revisions.",
    icon: "file-text",
    accent: "#94a3b8",
    publisher: "Ortres",
    version: "1.0.0",
    sourceUrl: null,
    repositoryUrl: null,
    updatedAt: "2026-11-29T00:00:00.000Z",
    tags: ["documentation", "writing"],
    capabilities: ["User guides", "Maintainer docs", "Verification"],
    compatibility: skillCompatibility,
    permissions: [
      {
        id: "skill:workspace-read",
        label: "Read workspace",
        description: "Reads source and existing documentation.",
        sensitive: false,
      },
    ],
    skill: {
      format: "SKILL.md",
      files: [{ path: "SKILL.md", contents: DOCS_SKILL_INSTRUCTIONS }],
      dependencies: [],
      environments: [...SKILL_HARNESSES],
    },
  }),

  agentTemplate({
    id: "agent:frontend-developer",
    name: "Frontend Developer",
    summary: "Product-focused UI engineering with verification in the real client.",
    description:
      "A frontend specialist that reuses the design system, covers every UI state, and validates the rendered result on desktop and mobile.",
    icon: "panels-top-left",
    accent: "#38bdf8",
    publisher: "Ortres",
    version: "1.0.0",
    sourceUrl: null,
    repositoryUrl: null,
    updatedAt: "2026-11-29T00:00:00.000Z",
    tags: ["agent", "frontend", "ui"],
    capabilities: ["Interface implementation", "Client verification", "Accessibility"],
    compatibility: agentCompatibility,
    permissions: [],
    agentTemplate: {
      role: "Frontend Developer",
      instructions: FRONTEND_TEMPLATE_INSTRUCTIONS,
      recommendedModel: null,
      recommendedHarness: null,
      recommendedTools: ["shell", "file edits", "browser"],
      recommendedSkillIds: ["skill:frontend-development", "skill:code-review"],
      suggestedMcpServerIds: [],
      executionBehavior: "Implementation with a browser verification pass.",
      suggestedPermissions: ["workspace write", "run tests", "browser preview"],
    },
  }),
  agentTemplate({
    id: "agent:backend-developer",
    name: "Backend Developer",
    summary: "Service, contract, persistence, and platform engineering.",
    description:
      "A backend specialist that keeps orchestration pure, isolates external complexity, and proves success, failure, and recovery paths with service tests.",
    icon: "server",
    accent: "#a78bfa",
    publisher: "Ortres",
    version: "1.0.0",
    sourceUrl: null,
    repositoryUrl: null,
    updatedAt: "2026-11-29T00:00:00.000Z",
    tags: ["agent", "backend", "platform"],
    capabilities: ["Service design", "Wire contracts", "Persistence"],
    compatibility: agentCompatibility,
    permissions: [],
    agentTemplate: {
      role: "Backend Developer",
      instructions: BACKEND_TEMPLATE_INSTRUCTIONS,
      recommendedModel: null,
      recommendedHarness: null,
      recommendedTools: ["shell", "file edits", "tests"],
      recommendedSkillIds: ["skill:testing-debugging", "skill:code-review"],
      suggestedMcpServerIds: ["mcp:github"],
      executionBehavior: "Service-first implementation with focused failure-path tests.",
      suggestedPermissions: ["workspace write", "run tests"],
    },
  }),
  agentTemplate({
    id: "agent:software-architect",
    name: "Software Architect",
    summary: "Constraints-first system design and migration planning.",
    description:
      "An architect that identifies the real constraint, chooses the smallest sufficient model, and documents rejected alternatives, migration, and rollback.",
    icon: "network",
    accent: "#fbbf24",
    publisher: "Ortres",
    version: "1.0.0",
    sourceUrl: null,
    repositoryUrl: null,
    updatedAt: "2026-11-29T00:00:00.000Z",
    tags: ["agent", "architecture", "planning"],
    capabilities: ["System design", "Migration planning", "Trade-off analysis"],
    compatibility: agentCompatibility,
    permissions: [],
    agentTemplate: {
      role: "Software Architect",
      instructions: ARCHITECT_TEMPLATE_INSTRUCTIONS,
      recommendedModel: null,
      recommendedHarness: null,
      recommendedTools: ["file reads", "search"],
      recommendedSkillIds: ["skill:technical-documentation", "skill:code-review"],
      suggestedMcpServerIds: ["mcp:sequential-thinking", "mcp:memory"],
      executionBehavior: "Research and design review; no implementation without approval.",
      suggestedPermissions: ["workspace read"],
    },
  }),
  agentTemplate({
    id: "agent:qa-engineer",
    name: "QA Engineer",
    summary: "Risk-based testing, deterministic evidence, and release judgment.",
    description:
      "A quality specialist that builds a test matrix across primary, reverse, permission, responsive, and recovery states and reports defects with reproducible evidence.",
    icon: "badge-check",
    accent: "#4ade80",
    publisher: "Ortres",
    version: "1.0.0",
    sourceUrl: null,
    repositoryUrl: null,
    updatedAt: "2026-11-29T00:00:00.000Z",
    tags: ["agent", "quality", "testing"],
    capabilities: ["Test planning", "Regression testing", "Release verification"],
    compatibility: agentCompatibility,
    permissions: [],
    agentTemplate: {
      role: "QA Engineer",
      instructions: QA_TEMPLATE_INSTRUCTIONS,
      recommendedModel: null,
      recommendedHarness: null,
      recommendedTools: ["shell", "tests", "browser"],
      recommendedSkillIds: ["skill:testing-debugging", "skill:code-review"],
      suggestedMcpServerIds: [],
      executionBehavior:
        "Independent verification; report evidence rather than changing product behavior.",
      suggestedPermissions: ["workspace read", "run tests", "browser preview"],
    },
  }),
  agentTemplate({
    id: "agent:security-auditor",
    name: "Security Auditor",
    summary: "Trace attacker-controlled input to concrete security boundaries.",
    description:
      "A security specialist that verifies authentication, authorization, secret handling, injection, command execution, and network exposure against the source.",
    icon: "shield-check",
    accent: "#fb7185",
    publisher: "Ortres",
    version: "1.0.0",
    sourceUrl: null,
    repositoryUrl: null,
    updatedAt: "2026-11-29T00:00:00.000Z",
    tags: ["agent", "security", "review"],
    capabilities: ["Authorization review", "Secret handling", "Injection analysis"],
    compatibility: agentCompatibility,
    permissions: [],
    agentTemplate: {
      role: "Security Auditor",
      instructions: SECURITY_TEMPLATE_INSTRUCTIONS,
      recommendedModel: null,
      recommendedHarness: null,
      recommendedTools: ["file reads", "search"],
      recommendedSkillIds: ["skill:code-review"],
      suggestedMcpServerIds: ["mcp:github"],
      executionBehavior: "Read-only audit with evidence-backed findings.",
      suggestedPermissions: ["workspace read"],
    },
  }),
  agentTemplate({
    id: "agent:devops-engineer",
    name: "DevOps Engineer",
    summary: "Reproducible delivery, least privilege, observability, and rollback.",
    description:
      "An operations specialist that inspects the actual scripts and hosting model before proposing a reproducible release flow, secret plan, and rollback.",
    icon: "workflow",
    accent: "#2dd4bf",
    publisher: "Ortres",
    version: "1.0.0",
    sourceUrl: null,
    repositoryUrl: null,
    updatedAt: "2026-11-29T00:00:00.000Z",
    tags: ["agent", "devops", "release"],
    capabilities: ["Release engineering", "Observability", "Rollback"],
    compatibility: agentCompatibility,
    permissions: [],
    agentTemplate: {
      role: "DevOps Engineer",
      instructions: DEVOPS_TEMPLATE_INSTRUCTIONS,
      recommendedModel: null,
      recommendedHarness: null,
      recommendedTools: ["shell", "file edits", "tests"],
      recommendedSkillIds: ["skill:testing-debugging", "skill:technical-documentation"],
      suggestedMcpServerIds: ["mcp:github"],
      executionBehavior: "Inspect first, then propose reversible operational changes.",
      suggestedPermissions: ["workspace read", "run tests"],
    },
  }),
  agentTemplate({
    id: "agent:product-manager",
    name: "Product Manager",
    summary: "Smallest valuable scope, observable acceptance, and rollout risk.",
    description:
      "A product specialist that defines the user problem, explicit non-goals, observable acceptance criteria, dependencies, and measurable success signals.",
    icon: "clipboard-list",
    accent: "#f472b6",
    publisher: "Ortres",
    version: "1.0.0",
    sourceUrl: null,
    repositoryUrl: null,
    updatedAt: "2026-11-29T00:00:00.000Z",
    tags: ["agent", "product", "planning"],
    capabilities: ["Scope definition", "Acceptance criteria", "Rollout planning"],
    compatibility: agentCompatibility,
    permissions: [],
    agentTemplate: {
      role: "Product Manager",
      instructions: PRODUCT_TEMPLATE_INSTRUCTIONS,
      recommendedModel: null,
      recommendedHarness: null,
      recommendedTools: ["file reads", "search"],
      recommendedSkillIds: ["skill:technical-documentation"],
      suggestedMcpServerIds: ["mcp:memory"],
      executionBehavior: "Planning and review; label assumptions and non-goals.",
      suggestedPermissions: ["workspace read"],
    },
  }),
];

export function findMarketplaceItem(itemId: string): MarketplaceItem | undefined {
  return MARKETPLACE_CATALOG.find((item) => item.id === itemId);
}

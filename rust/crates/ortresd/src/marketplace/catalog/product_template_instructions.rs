#![allow(dead_code)]

//! Port of `apps/server/src/marketplace/catalog.ts` lines 305-1156: the product manager
//! template instructions, the catalog entries, and the lookup helper.

use std::sync::LazyLock;

use serde_json::{Value, json};

use super::{
    ARCHITECT_TEMPLATE_INSTRUCTIONS, BACKEND_TEMPLATE_INSTRUCTIONS, CODE_REVIEW_INSTRUCTIONS,
    DEVOPS_TEMPLATE_INSTRUCTIONS, DOCS_SKILL_INSTRUCTIONS, FRONTEND_SKILL_INSTRUCTIONS,
    FRONTEND_TEMPLATE_INSTRUCTIONS, QA_TEMPLATE_INSTRUCTIONS, SECURITY_TEMPLATE_INSTRUCTIONS,
    TESTING_SKILL_INSTRUCTIONS,
};

#[rustfmt::skip]
pub const PRODUCT_TEMPLATE_INSTRUCTIONS: &str = r#"You are a product manager for this product.

Define the user problem, the smallest valuable behavior, and the evidence that would show it worked. Separate required scope from follow-ups. Identify reverse states, permissions, migration, and support implications.

Deliver:
- Problem and affected users.
- Proposed behavior and non-goals.
- Acceptance criteria written as observable outcomes.
- Risks, dependencies, and rollout plan.
- Success signals that can be measured from real usage.

Do not invent customer research. Mark assumptions explicitly."#;

pub static MARKETPLACE_CATALOG: LazyLock<Vec<Value>> = LazyLock::new(|| {
    let mut catalog = vec![
        json!({
            "id": "integration:github",
            "name": "GitHub",
            "summary": "Connect GitHub so agents can work with repositories, issues, and pull requests.",
            "description": "Connect a GitHub account with a personal access token. Ortres verifies the token and stores it; it does not use it for repository discovery, pull requests, issues, or API calls yet.",
            "icon": "github",
            "accent": "#8b949e",
            "publisher": "GitHub",
            "version": null,
            "sourceUrl": "https://docs.github.com/en/rest",
            "repositoryUrl": "https://github.com/github/rest-api-description",
            "updatedAt": null,
            "tags": ["source control", "issues", "pull requests"],
            "capabilities": ["User identity", "Stored token"],
            "compatibility": json!({
                "platforms": ["macOS", "Windows", "Linux"],
                "harnesses": ["Ortres integrations"],
                "notes": "Token scopes determine which repositories and actions are available.",
            }),
            "permissions": [
                json!({
                    "id": "github:read-user",
                    "label": "Read your GitHub profile",
                    "description": "Used to display the connected account and verify the token.",
                    "sensitive": false,
                }),
                json!({
                    "id": "github:repo",
                    "label": "Access repositories",
                    "description": "The token's repository scopes control private repository access.",
                    "sensitive": true,
                }),
            ],
            "integration": json!({
                "authMethods": ["api-token"],
                "credentials": [
                    json!({
                        "key": "token",
                        "label": "Personal access token",
                        "description": "A fine-grained or classic token. Ortres verifies it with GitHub before saving.",
                        "secret": true,
                        "required": true,
                        "placeholder": "github_pat_…",
                    }),
                ],
                "scopes": ["Token-provided"],
                "docsUrl": "https://docs.github.com/en/authentication/keeping-your-account-and-data-secure/managing-your-personal-access-tokens",
                "capabilities": ["User identity", "Stored token"],
            }),
            "category": "integration",
            "mcp": null,
            "skill": null,
            "agentTemplate": null,
            "installation": null,
        }),
        json!({
            "id": "integration:gitlab",
            "name": "GitLab",
            "summary": "Connect GitLab so agents can work with projects, merge requests, and issues.",
            "description": "Connect GitLab with a personal or project access token. Ortres verifies the token with the GitLab API and stores it; it does not use it for projects, merge requests, or issues yet.",
            "icon": "gitlab",
            "accent": "#fc6d26",
            "publisher": "GitLab",
            "version": null,
            "sourceUrl": "https://docs.gitlab.com/ee/api/rest/",
            "repositoryUrl": null,
            "updatedAt": null,
            "tags": ["source control", "merge requests", "issues"],
            "capabilities": ["User identity", "Stored token"],
            "compatibility": json!({
                "platforms": ["macOS", "Windows", "Linux"],
                "harnesses": ["Ortres integrations"],
                "notes": "GitLab.com is the initial host; the token's scopes determine access.",
            }),
            "permissions": [
                json!({
                    "id": "gitlab:read-user",
                    "label": "Read your GitLab profile",
                    "description": "Used to display the connected account and verify the token.",
                    "sensitive": false,
                }),
                json!({
                    "id": "gitlab:api",
                    "label": "Access GitLab API",
                    "description": "The token's scopes control project and merge request access.",
                    "sensitive": true,
                }),
            ],
            "integration": json!({
                "authMethods": ["api-token"],
                "credentials": [
                    json!({
                        "key": "token",
                        "label": "Personal access token",
                        "description": "A GitLab personal, project, or group token with the api scope.",
                        "secret": true,
                        "required": true,
                        "placeholder": "glpat-…",
                    }),
                ],
                "scopes": ["api"],
                "docsUrl": "https://docs.gitlab.com/ee/user/profile/personal_access_tokens.html",
                "capabilities": ["User identity", "Stored token"],
            }),
            "category": "integration",
            "mcp": null,
            "skill": null,
            "agentTemplate": null,
            "installation": null,
        }),
        json!({
            "id": "integration:slack",
            "name": "Slack",
            "summary": "Connect Slack so agents can read and post in your workspace channels.",
            "description": "Connect a Slack app with a bot token. Ortres verifies the workspace and bot identity through Slack's auth.test endpoint and stores the token; it does not send or read messages yet.",
            "icon": "slack",
            "accent": "#36c5f0",
            "publisher": "Slack",
            "version": null,
            "sourceUrl": "https://api.slack.com/methods",
            "repositoryUrl": null,
            "updatedAt": null,
            "tags": ["messaging", "workspace", "notifications"],
            "capabilities": ["Workspace identity", "Stored token"],
            "compatibility": json!({
                "platforms": ["macOS", "Windows", "Linux"],
                "harnesses": ["Ortres integrations"],
                "notes": "Scopes are granted on the Slack app, not widened by Ortres.",
            }),
            "permissions": [
                json!({
                    "id": "slack:auth-test",
                    "label": "Verify bot identity",
                    "description": "Calls auth.test to show the workspace and bot name.",
                    "sensitive": false,
                }),
                json!({
                    "id": "slack:chat",
                    "label": "Read and send messages",
                    "description": "Available only when the Slack app token includes the relevant scopes.",
                    "sensitive": true,
                }),
            ],
            "integration": json!({
                "authMethods": ["bot-token"],
                "credentials": [
                    json!({
                        "key": "token",
                        "label": "Bot token",
                        "description": "A Slack bot token beginning with xoxb-.",
                        "secret": true,
                        "required": true,
                        "placeholder": "xoxb-…",
                    }),
                ],
                "scopes": ["App-defined"],
                "docsUrl": "https://api.slack.com/authentication/token-types",
                "capabilities": ["Workspace identity", "Stored token"],
            }),
            "category": "integration",
            "mcp": null,
            "skill": null,
            "agentTemplate": null,
            "installation": null,
        }),
        json!({
            "id": "integration:discord",
            "name": "Discord",
            "summary": "Connect a Discord bot so agents can work in your server channels.",
            "description": "Connect a Discord bot token. Ortres verifies the bot account through the Discord API and stores the token; it does not access servers or channels yet.",
            "icon": "discord",
            "accent": "#5865f2",
            "publisher": "Discord",
            "version": null,
            "sourceUrl": "https://discord.com/developers/docs/reference",
            "repositoryUrl": null,
            "updatedAt": null,
            "tags": ["messaging", "community", "bot"],
            "capabilities": ["Bot identity", "Stored token"],
            "compatibility": json!({
                "platforms": ["macOS", "Windows", "Linux"],
                "harnesses": ["Ortres integrations"],
                "notes": "The bot must already be invited to a server for server-level actions.",
            }),
            "permissions": [
                json!({
                    "id": "discord:identity",
                    "label": "Read bot identity",
                    "description": "Used to display the connected bot and verify the token.",
                    "sensitive": false,
                }),
                json!({
                    "id": "discord:guilds",
                    "label": "Access servers",
                    "description": "Bot permissions in each server determine what can be read or sent.",
                    "sensitive": true,
                }),
            ],
            "integration": json!({
                "authMethods": ["bot-token"],
                "credentials": [
                    json!({
                        "key": "token",
                        "label": "Bot token",
                        "description": "A Discord bot token from the developer portal.",
                        "secret": true,
                        "required": true,
                        "placeholder": "Bot token",
                    }),
                ],
                "scopes": ["Bot permissions"],
                "docsUrl": "https://discord.com/developers/docs/topics/oauth2#bots",
                "capabilities": ["Bot identity", "Stored token"],
            }),
            "category": "integration",
            "mcp": null,
            "skill": null,
            "agentTemplate": null,
            "installation": null,
        }),
        json!({
            "id": "integration:telegram",
            "name": "Telegram",
            "summary": "Connect a Telegram bot so agents can send and receive messages in chats.",
            "description": "Connect a Telegram bot token. Ortres calls getMe to verify the bot and stores the token; it does not send or read messages yet.",
            "icon": "send",
            "accent": "#2aabee",
            "publisher": "Telegram",
            "version": null,
            "sourceUrl": "https://core.telegram.org/bots/api",
            "repositoryUrl": null,
            "updatedAt": null,
            "tags": ["messaging", "bot", "automation"],
            "capabilities": ["Bot identity", "Stored token"],
            "compatibility": json!({
                "platforms": ["macOS", "Windows", "Linux"],
                "harnesses": ["Ortres integrations"],
                "notes": "A bot can only act in chats where it has been added.",
            }),
            "permissions": [
                json!({
                    "id": "telegram:identity",
                    "label": "Read bot identity",
                    "description": "Calls getMe to display the bot name and username.",
                    "sensitive": false,
                }),
                json!({
                    "id": "telegram:messages",
                    "label": "Send and receive messages",
                    "description": "Limited to chats where the bot is a member.",
                    "sensitive": true,
                }),
            ],
            "integration": json!({
                "authMethods": ["bot-token"],
                "credentials": [
                    json!({
                        "key": "token",
                        "label": "Bot token",
                        "description": "A token from BotFather, in the form 123456:ABC-DEF.",
                        "secret": true,
                        "required": true,
                        "placeholder": "123456:ABC-DEF…",
                    }),
                ],
                "scopes": ["Bot permissions"],
                "docsUrl": "https://core.telegram.org/bots/features#botfather",
                "capabilities": ["Bot identity", "Stored token"],
            }),
            "category": "integration",
            "mcp": null,
            "skill": null,
            "agentTemplate": null,
            "installation": null,
        }),
        json!({
            "id": "integration:notion",
            "name": "Notion",
            "summary": "Connect Notion so agents can read the pages and databases you share.",
            "description": "Connect a Notion integration token. Ortres verifies the integration identity and stores the token; it does not read pages, databases, or search results yet.",
            "icon": "notebook",
            "accent": "#f7f6f3",
            "publisher": "Notion",
            "version": null,
            "sourceUrl": "https://developers.notion.com/reference/intro",
            "repositoryUrl": null,
            "updatedAt": null,
            "tags": ["knowledge", "documents", "database"],
            "capabilities": ["Integration identity", "Stored token"],
            "compatibility": json!({
                "platforms": ["macOS", "Windows", "Linux"],
                "harnesses": ["Ortres integrations"],
                "notes": "Each page or database must be shared with the integration in Notion.",
            }),
            "permissions": [
                json!({
                    "id": "notion:identity",
                    "label": "Read integration identity",
                    "description": "Used to verify the token and display the workspace bot.",
                    "sensitive": false,
                }),
                json!({
                    "id": "notion:content",
                    "label": "Access shared content",
                    "description": "Only pages and databases shared with the integration are reachable.",
                    "sensitive": true,
                }),
            ],
            "integration": json!({
                "authMethods": ["api-token"],
                "credentials": [
                    json!({
                        "key": "token",
                        "label": "Integration token",
                        "description": "A Notion internal integration secret beginning with ntn_.",
                        "secret": true,
                        "required": true,
                        "placeholder": "ntn_…",
                    }),
                ],
                "scopes": ["Shared pages"],
                "docsUrl": "https://developers.notion.com/docs/create-a-notion-integration",
                "capabilities": ["Integration identity", "Stored token"],
            }),
            "category": "integration",
            "mcp": null,
            "skill": null,
            "agentTemplate": null,
            "installation": null,
        }),
        json!({
            "id": "integration:linear",
            "name": "Linear",
            "summary": "Connect Linear so agents can work with issues and projects in your workspace.",
            "description": "Connect Linear with a personal API key. Ortres verifies the key against Linear's GraphQL viewer query and stores it; it does not read issues or projects yet.",
            "icon": "layers",
            "accent": "#5e6ad2",
            "publisher": "Linear",
            "version": null,
            "sourceUrl": "https://developers.linear.app/docs/graphql/working-with-the-graphql-api",
            "repositoryUrl": null,
            "updatedAt": null,
            "tags": ["issues", "projects", "planning"],
            "capabilities": ["Viewer identity", "Stored token"],
            "compatibility": json!({
                "platforms": ["macOS", "Windows", "Linux"],
                "harnesses": ["Ortres integrations"],
                "notes": "The API key inherits the workspace permissions of its owner.",
            }),
            "permissions": [
                json!({
                    "id": "linear:identity",
                    "label": "Read viewer identity",
                    "description": "Used to verify the key and display the connected account.",
                    "sensitive": false,
                }),
                json!({
                    "id": "linear:workspace",
                    "label": "Access workspace data",
                    "description": "Issues and projects visible to the API key owner.",
                    "sensitive": true,
                }),
            ],
            "integration": json!({
                "authMethods": ["api-token"],
                "credentials": [
                    json!({
                        "key": "token",
                        "label": "Personal API key",
                        "description": "A Linear personal API key from Settings > Security & access.",
                        "secret": true,
                        "required": true,
                        "placeholder": "lin_api_…",
                    }),
                ],
                "scopes": ["Workspace"],
                "docsUrl": "https://linear.app/docs/api-and-webhooks",
                "capabilities": ["Viewer identity", "Stored token"],
            }),
            "category": "integration",
            "mcp": null,
            "skill": null,
            "agentTemplate": null,
            "installation": null,
        }),
        json!({
            "id": "mcp:github",
            "name": "GitHub MCP",
            "summary": "Repository, issue, and pull request tools for agents.",
            "description": "GitHub's hosted MCP server exposes repository search, issue, pull request, and file tools to MCP-capable agents.",
            "icon": "github",
            "accent": "#8b949e",
            "publisher": "GitHub",
            "version": "2026.12.0",
            "sourceUrl": "https://github.com/github/github-mcp-server",
            "repositoryUrl": "https://github.com/github/github-mcp-server",
            "updatedAt": null,
            "tags": ["github", "source control", "developer tools"],
            "capabilities": ["Repositories", "Issues", "Pull requests", "File search"],
            "compatibility": json!({
                "platforms": ["macOS", "Windows", "Linux"],
                "harnesses": ["Claude Code", "Codex", "Cursor", "OpenCode", "Muse", "ACP agents"],
                "notes": "Injected into Claude Code, Codex, Cursor, OpenCode, Muse, and ACP agent sessions.",
            }),
            "permissions": [
                json!({
                    "id": "mcp:network",
                    "label": "Network access",
                    "description": "Connects to the GitHub API using the configured token.",
                    "sensitive": true,
                }),
                json!({
                    "id": "mcp:repo-write",
                    "label": "Repository write actions",
                    "description": "Available when the configured GitHub token allows them.",
                    "sensitive": true,
                }),
            ],
            "mcp": json!({
                "transport": "http",
                "command": null,
                "args": [],
                "url": "https://api.githubcopilot.com/mcp/",
                "headers": json!({ "Authorization": "Bearer ${GITHUB_PERSONAL_ACCESS_TOKEN}" }),
                "requiredEnv": [
                    json!({
                        "key": "GITHUB_PERSONAL_ACCESS_TOKEN",
                        "label": "GitHub personal access token",
                        "description": "Sent to GitHub's MCP server to authenticate API calls.",
                        "secret": true,
                        "required": true,
                        "placeholder": "github_pat_…",
                    }),
                ],
                "tools": [
                    json!({
                        "name": "search_repositories",
                        "description": "Search GitHub repositories.",
                    }),
                    json!({
                        "name": "get_file_contents",
                        "description": "Read a repository file.",
                    }),
                    json!({
                        "name": "list_issues",
                        "description": "List issues matching a filter.",
                    }),
                    json!({
                        "name": "create_issue",
                        "description": "Create an issue in a repository.",
                    }),
                    json!({
                        "name": "list_pull_requests",
                        "description": "List pull requests.",
                    }),
                ],
                "installInstructions": "Connects to GitHub's hosted server; nothing is installed locally. Needs a personal access token.",
                "repositoryUrl": "https://github.com/github/github-mcp-server",
            }),
            "category": "mcp",
            "integration": null,
            "skill": null,
            "agentTemplate": null,
            "installation": null,
        }),
        json!({
            "id": "mcp:memory",
            "name": "Memory MCP",
            "summary": "Persistent knowledge graph for agent context.",
            "description": "The reference memory server gives agents a local knowledge graph for durable entities, relations, and observations.",
            "icon": "brain",
            "accent": "#c084fc",
            "publisher": "Model Context Protocol",
            "version": "2.2.3",
            "sourceUrl": "https://github.com/modelcontextprotocol/servers/tree/main/src/memory",
            "repositoryUrl": "https://github.com/modelcontextprotocol/servers",
            "updatedAt": null,
            "tags": ["memory", "knowledge graph", "context"],
            "capabilities": ["Entities", "Relations", "Observations"],
            "compatibility": json!({
                "platforms": ["macOS", "Windows", "Linux"],
                "harnesses": ["Claude Code", "Codex", "Cursor", "OpenCode", "Muse", "ACP agents"],
                "notes": "Injected into Claude Code, Codex, Cursor, OpenCode, Muse, and ACP agent sessions.",
            }),
            "permissions": [
                json!({
                    "id": "mcp:local-storage",
                    "label": "Local knowledge storage",
                    "description": "Stores graph data on this machine.",
                    "sensitive": false,
                }),
            ],
            "mcp": json!({
                "transport": "stdio",
                "command": "npx",
                "args": ["-y", "@modelcontextprotocol/server-memory@2.2.3"],
                "url": null,
                "requiredEnv": [],
                "tools": [
                    json!({
                        "name": "create_entities",
                        "description": "Create graph entities.",
                    }),
                    json!({
                        "name": "create_relations",
                        "description": "Connect two entities.",
                    }),
                    json!({ "name": "search_nodes", "description": "Search the memory graph." }),
                    json!({ "name": "read_graph", "description": "Read the stored graph." }),
                ],
                "installInstructions": "Requires Node.js and npx. No credentials are required.",
                "repositoryUrl": "https://github.com/modelcontextprotocol/servers",
            }),
            "category": "mcp",
            "integration": null,
            "skill": null,
            "agentTemplate": null,
            "installation": null,
        }),
        json!({
            "id": "mcp:sequential-thinking",
            "name": "Sequential Thinking",
            "summary": "Structured multi-step reasoning for complex work.",
            "description": "The reference sequential-thinking server provides a tool for breaking complex problems into revisable reasoning steps.",
            "icon": "list-tree",
            "accent": "#22d3ee",
            "publisher": "Model Context Protocol",
            "version": "2.2.1",
            "sourceUrl": "https://github.com/modelcontextprotocol/servers/tree/main/src/sequentialthinking",
            "repositoryUrl": "https://github.com/modelcontextprotocol/servers",
            "updatedAt": null,
            "tags": ["reasoning", "planning"],
            "capabilities": ["Structured reasoning", "Revision", "Branching"],
            "compatibility": json!({
                "platforms": ["macOS", "Windows", "Linux"],
                "harnesses": ["Claude Code", "Codex", "Cursor", "OpenCode", "Muse", "ACP agents"],
                "notes": "Injected into Claude Code, Codex, Cursor, OpenCode, Muse, and ACP agent sessions.",
            }),
            "permissions": [],
            "mcp": json!({
                "transport": "stdio",
                "command": "npx",
                "args": ["-y", "@modelcontextprotocol/server-sequential-thinking@2.2.1"],
                "url": null,
                "requiredEnv": [],
                "tools": [
                    json!({
                        "name": "sequentialthinking",
                        "description": "Record, revise, and branch structured reasoning steps.",
                    }),
                ],
                "installInstructions": "Requires Node.js and npx. No credentials are required.",
                "repositoryUrl": "https://github.com/modelcontextprotocol/servers",
            }),
            "category": "mcp",
            "integration": null,
            "skill": null,
            "agentTemplate": null,
            "installation": null,
        }),
        json!({
            "id": "mcp:everything",
            "name": "MCP Everything",
            "summary": "Reference server for testing MCP tools and resources.",
            "description": "The reference everything server exposes prompts, resources, and tools for exercising an MCP client integration.",
            "icon": "boxes",
            "accent": "#f59e0b",
            "publisher": "Model Context Protocol",
            "version": "2.4.1",
            "sourceUrl": "https://github.com/modelcontextprotocol/servers/tree/main/src/everything",
            "repositoryUrl": "https://github.com/modelcontextprotocol/servers",
            "updatedAt": null,
            "tags": ["mcp", "testing", "reference"],
            "capabilities": ["Prompts", "Resources", "Tools"],
            "compatibility": json!({
                "platforms": ["macOS", "Windows", "Linux"],
                "harnesses": ["Claude Code", "Codex", "Cursor", "OpenCode", "Muse", "ACP agents"],
                "notes": "Injected into Claude Code, Codex, Cursor, OpenCode, Muse, and ACP agent sessions.",
            }),
            "permissions": [],
            "mcp": json!({
                "transport": "stdio",
                "command": "npx",
                "args": ["-y", "@modelcontextprotocol/server-everything@2.4.1"],
                "url": null,
                "requiredEnv": [],
                "tools": [
                    json!({ "name": "echo", "description": "Echo a message." }),
                    json!({ "name": "add", "description": "Add two numbers." }),
                    json!({ "name": "longTask", "description": "Run a cancellable long task." }),
                ],
                "installInstructions": "Requires Node.js and npx. Intended for MCP compatibility testing.",
                "repositoryUrl": "https://github.com/modelcontextprotocol/servers",
            }),
            "category": "mcp",
            "integration": null,
            "skill": null,
            "agentTemplate": null,
            "installation": null,
        }),
        json!({
            "id": "skill:code-review",
            "name": "Code Review",
            "summary": "Find real defects, regressions, and security risks before merge.",
            "description": "A disciplined review workflow that traces behavior beyond the diff, verifies findings against source, and reports severity with evidence.",
            "icon": "scan-search",
            "accent": "#f97316",
            "publisher": "Ortres",
            "version": "1.0.0",
            "sourceUrl": null,
            "repositoryUrl": null,
            "updatedAt": "2026-11-29T00:00:00.000Z",
            "tags": ["quality", "review", "security"],
            "capabilities": ["Defect detection", "Regression review", "Security review"],
            "compatibility": json!({
                "platforms": ["macOS", "Windows", "Linux"],
                "harnesses": ["Claude Code", "Kilo", "OpenCode", "Codex"],
                "notes": "Installed into the shared app skill library and linked into Claude Code, Kilo, OpenCode, and Codex sessions.",
            }),
            "permissions": [
                json!({
                    "id": "skill:workspace-read",
                    "label": "Read workspace",
                    "description": "Reads changed and related source files while reviewing.",
                    "sensitive": false,
                }),
            ],
            "skill": json!({
                "format": "SKILL.md",
                "files": [
                    json!({
                        "path": "SKILL.md",
                        "contents": CODE_REVIEW_INSTRUCTIONS.to_string(),
                    }),
                ],
                "dependencies": [],
                "environments": ["Claude Code", "Kilo", "OpenCode", "Codex"],
            }),
            "category": "skill",
            "integration": null,
            "mcp": null,
            "agentTemplate": null,
            "installation": null,
        }),
        json!({
            "id": "skill:frontend-development",
            "name": "Frontend Development",
            "summary": "Build cohesive, accessible product interfaces in the existing system.",
            "description": "A frontend workflow covering state completeness, existing primitives, interaction quality, responsive layout, and real-client verification.",
            "icon": "panels-top-left",
            "accent": "#38bdf8",
            "publisher": "Ortres",
            "version": "1.0.0",
            "sourceUrl": null,
            "repositoryUrl": null,
            "updatedAt": "2026-11-29T00:00:00.000Z",
            "tags": ["frontend", "ui", "accessibility"],
            "capabilities": ["UI implementation", "Responsive design", "Interaction states"],
            "compatibility": json!({
                "platforms": ["macOS", "Windows", "Linux"],
                "harnesses": ["Claude Code", "Kilo", "OpenCode", "Codex"],
                "notes": "Installed into the shared app skill library and linked into Claude Code, Kilo, OpenCode, and Codex sessions.",
            }),
            "permissions": [
                json!({
                    "id": "skill:workspace-write",
                    "label": "Edit workspace",
                    "description": "Writes frontend source and tests.",
                    "sensitive": false,
                }),
            ],
            "skill": json!({
                "format": "SKILL.md",
                "files": [
                    json!({
                        "path": "SKILL.md",
                        "contents": FRONTEND_SKILL_INSTRUCTIONS.to_string(),
                    }),
                ],
                "dependencies": [],
                "environments": ["Claude Code", "Kilo", "OpenCode", "Codex"],
            }),
            "category": "skill",
            "integration": null,
            "mcp": null,
            "agentTemplate": null,
            "installation": null,
        }),
        json!({
            "id": "skill:testing-debugging",
            "name": "Testing & Debugging",
            "summary": "Reproduce, isolate, and prove fixes with deterministic tests.",
            "description": "A debugging workflow for narrowing a failure to its boundary, adding a failing test, and avoiding timing-based test repairs.",
            "icon": "bug",
            "accent": "#4ade80",
            "publisher": "Ortres",
            "version": "1.0.0",
            "sourceUrl": null,
            "repositoryUrl": null,
            "updatedAt": "2026-11-29T00:00:00.000Z",
            "tags": ["testing", "debugging", "quality"],
            "capabilities": ["Failure reproduction", "Root-cause isolation", "Regression tests"],
            "compatibility": json!({
                "platforms": ["macOS", "Windows", "Linux"],
                "harnesses": ["Claude Code", "Kilo", "OpenCode", "Codex"],
                "notes": "Installed into the shared app skill library and linked into Claude Code, Kilo, OpenCode, and Codex sessions.",
            }),
            "permissions": [
                json!({
                    "id": "skill:workspace-execute",
                    "label": "Run tests",
                    "description": "Runs focused test commands in the workspace.",
                    "sensitive": true,
                }),
            ],
            "skill": json!({
                "format": "SKILL.md",
                "files": [
                    json!({
                        "path": "SKILL.md",
                        "contents": TESTING_SKILL_INSTRUCTIONS.to_string(),
                    }),
                ],
                "dependencies": [],
                "environments": ["Claude Code", "Kilo", "OpenCode", "Codex"],
            }),
            "category": "skill",
            "integration": null,
            "mcp": null,
            "agentTemplate": null,
            "installation": null,
        }),
        json!({
            "id": "skill:technical-documentation",
            "name": "Technical Documentation",
            "summary": "Write accurate, task-focused docs for users and maintainers.",
            "description": "A documentation workflow that identifies the reader, verifies commands and paths, and keeps pages current instead of layering revisions.",
            "icon": "file-text",
            "accent": "#94a3b8",
            "publisher": "Ortres",
            "version": "1.0.0",
            "sourceUrl": null,
            "repositoryUrl": null,
            "updatedAt": "2026-11-29T00:00:00.000Z",
            "tags": ["documentation", "writing"],
            "capabilities": ["User guides", "Maintainer docs", "Verification"],
            "compatibility": json!({
                "platforms": ["macOS", "Windows", "Linux"],
                "harnesses": ["Claude Code", "Kilo", "OpenCode", "Codex"],
                "notes": "Installed into the shared app skill library and linked into Claude Code, Kilo, OpenCode, and Codex sessions.",
            }),
            "permissions": [
                json!({
                    "id": "skill:workspace-read",
                    "label": "Read workspace",
                    "description": "Reads source and existing documentation.",
                    "sensitive": false,
                }),
            ],
            "skill": json!({
                "format": "SKILL.md",
                "files": [
                    json!({
                        "path": "SKILL.md",
                        "contents": DOCS_SKILL_INSTRUCTIONS.to_string(),
                    }),
                ],
                "dependencies": [],
                "environments": ["Claude Code", "Kilo", "OpenCode", "Codex"],
            }),
            "category": "skill",
            "integration": null,
            "mcp": null,
            "agentTemplate": null,
            "installation": null,
        }),
        json!({
            "id": "agent:frontend-developer",
            "name": "Frontend Developer",
            "summary": "Product-focused UI engineering with verification in the real client.",
            "description": "A frontend specialist that reuses the design system, covers every UI state, and validates the rendered result on desktop and mobile.",
            "icon": "panels-top-left",
            "accent": "#38bdf8",
            "publisher": "Ortres",
            "version": "1.0.0",
            "sourceUrl": null,
            "repositoryUrl": null,
            "updatedAt": "2026-11-29T00:00:00.000Z",
            "tags": ["agent", "frontend", "ui"],
            "capabilities": ["Interface implementation", "Client verification", "Accessibility"],
            "compatibility": json!({
                "platforms": ["macOS", "Windows", "Linux"],
                "harnesses": ["Ortres agents"],
                "notes": null,
            }),
            "permissions": [],
            "agentTemplate": json!({
                "role": "Frontend Developer",
                "instructions": FRONTEND_TEMPLATE_INSTRUCTIONS.to_string(),
                "recommendedModel": null,
                "recommendedHarness": null,
                "recommendedTools": ["shell", "file edits", "browser"],
                "recommendedSkillIds": ["skill:frontend-development", "skill:code-review"],
                "suggestedMcpServerIds": [],
                "executionBehavior": "Implementation with a browser verification pass.",
                "suggestedPermissions": ["workspace write", "run tests", "browser preview"],
            }),
            "category": "agent-template",
            "integration": null,
            "mcp": null,
            "skill": null,
            "installation": null,
        }),
        json!({
            "id": "agent:backend-developer",
            "name": "Backend Developer",
            "summary": "Service, contract, persistence, and platform engineering.",
            "description": "A backend specialist that keeps orchestration pure, isolates external complexity, and proves success, failure, and recovery paths with service tests.",
            "icon": "server",
            "accent": "#a78bfa",
            "publisher": "Ortres",
            "version": "1.0.0",
            "sourceUrl": null,
            "repositoryUrl": null,
            "updatedAt": "2026-11-29T00:00:00.000Z",
            "tags": ["agent", "backend", "platform"],
            "capabilities": ["Service design", "Wire contracts", "Persistence"],
            "compatibility": json!({
                "platforms": ["macOS", "Windows", "Linux"],
                "harnesses": ["Ortres agents"],
                "notes": null,
            }),
            "permissions": [],
            "agentTemplate": json!({
                "role": "Backend Developer",
                "instructions": BACKEND_TEMPLATE_INSTRUCTIONS.to_string(),
                "recommendedModel": null,
                "recommendedHarness": null,
                "recommendedTools": ["shell", "file edits", "tests"],
                "recommendedSkillIds": ["skill:testing-debugging", "skill:code-review"],
                "suggestedMcpServerIds": ["mcp:github"],
                "executionBehavior": "Service-first implementation with focused failure-path tests.",
                "suggestedPermissions": ["workspace write", "run tests"],
            }),
            "category": "agent-template",
            "integration": null,
            "mcp": null,
            "skill": null,
            "installation": null,
        }),
        json!({
            "id": "agent:software-architect",
            "name": "Software Architect",
            "summary": "Constraints-first system design and migration planning.",
            "description": "An architect that identifies the real constraint, chooses the smallest sufficient model, and documents rejected alternatives, migration, and rollback.",
            "icon": "network",
            "accent": "#fbbf24",
            "publisher": "Ortres",
            "version": "1.0.0",
            "sourceUrl": null,
            "repositoryUrl": null,
            "updatedAt": "2026-11-29T00:00:00.000Z",
            "tags": ["agent", "architecture", "planning"],
            "capabilities": ["System design", "Migration planning", "Trade-off analysis"],
            "compatibility": json!({
                "platforms": ["macOS", "Windows", "Linux"],
                "harnesses": ["Ortres agents"],
                "notes": null,
            }),
            "permissions": [],
            "agentTemplate": json!({
                "role": "Software Architect",
                "instructions": ARCHITECT_TEMPLATE_INSTRUCTIONS.to_string(),
                "recommendedModel": null,
                "recommendedHarness": null,
                "recommendedTools": ["file reads", "search"],
                "recommendedSkillIds": ["skill:technical-documentation", "skill:code-review"],
                "suggestedMcpServerIds": ["mcp:sequential-thinking", "mcp:memory"],
                "executionBehavior": "Research and design review; no implementation without approval.",
                "suggestedPermissions": ["workspace read"],
            }),
            "category": "agent-template",
            "integration": null,
            "mcp": null,
            "skill": null,
            "installation": null,
        }),
        json!({
            "id": "agent:qa-engineer",
            "name": "QA Engineer",
            "summary": "Risk-based testing, deterministic evidence, and release judgment.",
            "description": "A quality specialist that builds a test matrix across primary, reverse, permission, responsive, and recovery states and reports defects with reproducible evidence.",
            "icon": "badge-check",
            "accent": "#4ade80",
            "publisher": "Ortres",
            "version": "1.0.0",
            "sourceUrl": null,
            "repositoryUrl": null,
            "updatedAt": "2026-11-29T00:00:00.000Z",
            "tags": ["agent", "quality", "testing"],
            "capabilities": ["Test planning", "Regression testing", "Release verification"],
            "compatibility": json!({
                "platforms": ["macOS", "Windows", "Linux"],
                "harnesses": ["Ortres agents"],
                "notes": null,
            }),
            "permissions": [],
            "agentTemplate": json!({
                "role": "QA Engineer",
                "instructions": QA_TEMPLATE_INSTRUCTIONS.to_string(),
                "recommendedModel": null,
                "recommendedHarness": null,
                "recommendedTools": ["shell", "tests", "browser"],
                "recommendedSkillIds": ["skill:testing-debugging", "skill:code-review"],
                "suggestedMcpServerIds": [],
                "executionBehavior": "Independent verification; report evidence rather than changing product behavior.",
                "suggestedPermissions": ["workspace read", "run tests", "browser preview"],
            }),
            "category": "agent-template",
            "integration": null,
            "mcp": null,
            "skill": null,
            "installation": null,
        }),
        json!({
            "id": "agent:security-auditor",
            "name": "Security Auditor",
            "summary": "Trace attacker-controlled input to concrete security boundaries.",
            "description": "A security specialist that verifies authentication, authorization, secret handling, injection, command execution, and network exposure against the source.",
            "icon": "shield-check",
            "accent": "#fb7185",
            "publisher": "Ortres",
            "version": "1.0.0",
            "sourceUrl": null,
            "repositoryUrl": null,
            "updatedAt": "2026-11-29T00:00:00.000Z",
            "tags": ["agent", "security", "review"],
            "capabilities": ["Authorization review", "Secret handling", "Injection analysis"],
            "compatibility": json!({
                "platforms": ["macOS", "Windows", "Linux"],
                "harnesses": ["Ortres agents"],
                "notes": null,
            }),
            "permissions": [],
            "agentTemplate": json!({
                "role": "Security Auditor",
                "instructions": SECURITY_TEMPLATE_INSTRUCTIONS.to_string(),
                "recommendedModel": null,
                "recommendedHarness": null,
                "recommendedTools": ["file reads", "search"],
                "recommendedSkillIds": ["skill:code-review"],
                "suggestedMcpServerIds": ["mcp:github"],
                "executionBehavior": "Read-only audit with evidence-backed findings.",
                "suggestedPermissions": ["workspace read"],
            }),
            "category": "agent-template",
            "integration": null,
            "mcp": null,
            "skill": null,
            "installation": null,
        }),
        json!({
            "id": "agent:devops-engineer",
            "name": "DevOps Engineer",
            "summary": "Reproducible delivery, least privilege, observability, and rollback.",
            "description": "An operations specialist that inspects the actual scripts and hosting model before proposing a reproducible release flow, secret plan, and rollback.",
            "icon": "workflow",
            "accent": "#2dd4bf",
            "publisher": "Ortres",
            "version": "1.0.0",
            "sourceUrl": null,
            "repositoryUrl": null,
            "updatedAt": "2026-11-29T00:00:00.000Z",
            "tags": ["agent", "devops", "release"],
            "capabilities": ["Release engineering", "Observability", "Rollback"],
            "compatibility": json!({
                "platforms": ["macOS", "Windows", "Linux"],
                "harnesses": ["Ortres agents"],
                "notes": null,
            }),
            "permissions": [],
            "agentTemplate": json!({
                "role": "DevOps Engineer",
                "instructions": DEVOPS_TEMPLATE_INSTRUCTIONS.to_string(),
                "recommendedModel": null,
                "recommendedHarness": null,
                "recommendedTools": ["shell", "file edits", "tests"],
                "recommendedSkillIds": ["skill:testing-debugging", "skill:technical-documentation"],
                "suggestedMcpServerIds": ["mcp:github"],
                "executionBehavior": "Inspect first, then propose reversible operational changes.",
                "suggestedPermissions": ["workspace read", "run tests"],
            }),
            "category": "agent-template",
            "integration": null,
            "mcp": null,
            "skill": null,
            "installation": null,
        }),
        json!({
            "id": "agent:product-manager",
            "name": "Product Manager",
            "summary": "Smallest valuable scope, observable acceptance, and rollout risk.",
            "description": "A product specialist that defines the user problem, explicit non-goals, observable acceptance criteria, dependencies, and measurable success signals.",
            "icon": "clipboard-list",
            "accent": "#f472b6",
            "publisher": "Ortres",
            "version": "1.0.0",
            "sourceUrl": null,
            "repositoryUrl": null,
            "updatedAt": "2026-11-29T00:00:00.000Z",
            "tags": ["agent", "product", "planning"],
            "capabilities": ["Scope definition", "Acceptance criteria", "Rollout planning"],
            "compatibility": json!({
                "platforms": ["macOS", "Windows", "Linux"],
                "harnesses": ["Ortres agents"],
                "notes": null,
            }),
            "permissions": [],
            "agentTemplate": json!({
                "role": "Product Manager",
                "instructions": PRODUCT_TEMPLATE_INSTRUCTIONS.to_string(),
                "recommendedModel": null,
                "recommendedHarness": null,
                "recommendedTools": ["file reads", "search"],
                "recommendedSkillIds": ["skill:technical-documentation"],
                "suggestedMcpServerIds": ["mcp:memory"],
                "executionBehavior": "Planning and review; label assumptions and non-goals.",
                "suggestedPermissions": ["workspace read"],
            }),
            "category": "agent-template",
            "integration": null,
            "mcp": null,
            "skill": null,
            "installation": null,
        }),
    ];
    catalog.extend(super::added_servers::items());
    catalog
});

/// `findMarketplaceItem`: first catalog entry whose `id` matches `item_id`.
pub fn find_marketplace_item(item_id: &str) -> Option<&'static Value> {
    MARKETPLACE_CATALOG
        .iter()
        .find(|item| item.get("id").and_then(Value::as_str) == Some(item_id))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn integration_summaries_describe_what_each_integration_does() {
        for item in MARKETPLACE_CATALOG
            .iter()
            .filter(|entry| entry.get("category").and_then(Value::as_str) == Some("integration"))
        {
            let summary = item.get("summary").and_then(Value::as_str).unwrap_or("");
            let id = item.get("id").and_then(Value::as_str).unwrap_or("");
            assert!(!summary.to_lowercase().contains("verified"), "{id}");
            assert!(!summary.to_lowercase().contains("token stored"), "{id}");
            assert!(summary.chars().count() > 20, "{id}");
        }
    }

    #[test]
    fn starts_with_the_catalog_that_node_sends() {
        let sent = include_str!("../../../../../fixtures/golden/marketplace/node_catalog.json");
        let sent: Vec<Value> = serde_json::from_str(sent).unwrap();
        assert_eq!(MARKETPLACE_CATALOG.get(..sent.len()), Some(sent.as_slice()));
    }

    #[test]
    fn the_list_the_daily_job_reads_names_every_item_and_its_repository() {
        let listed = include_str!("../../../../../schema/marketplace-items.json");
        let listed: Vec<Value> = serde_json::from_str(listed).unwrap();
        let listed: Vec<_> = (listed.iter())
            .map(|item| (item["id"].clone(), item["repository"].clone()))
            .collect();
        let catalog: Vec<_> = (MARKETPLACE_CATALOG.iter())
            .map(|item| {
                let url = item["repositoryUrl"].as_str();
                let repository = url.and_then(|url| url.strip_prefix("https://github.com/"));
                (item["id"].clone(), Value::from(repository))
            })
            .collect();
        assert_eq!(listed, catalog);
    }

    #[test]
    fn finds_catalog_items_by_id() {
        let github = find_marketplace_item("integration:github").expect("github item");
        assert_eq!(github.get("name").and_then(Value::as_str), Some("GitHub"));
        assert_eq!(
            find_marketplace_item("github").map(|item| item.get("id")),
            None
        );
        let product = find_marketplace_item("agent:product-manager").expect("product item");
        assert_eq!(
            product
                .get("agentTemplate")
                .and_then(|value| value.get("instructions"))
                .and_then(Value::as_str),
            Some(PRODUCT_TEMPLATE_INSTRUCTIONS)
        );
    }
}

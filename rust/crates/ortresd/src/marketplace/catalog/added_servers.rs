//! Servers the catalog gained after the port from Node. Each is published by its maker, and its
//! version is pinned, so a new release never runs before the catalog names it.

use serde_json::{Value, json};

use super::{mcp, mcp_compatibility};

struct Key {
    name: &'static str,
    label: &'static str,
    hint: &'static str,
    placeholder: &'static str,
}

struct Server {
    id: &'static str,
    name: &'static str,
    summary: &'static str,
    description: &'static str,
    icon: &'static str,
    accent: &'static str,
    publisher: &'static str,
    repository: &'static str,
    package: &'static str,
    version: &'static str,
    /// After the package name on the command line.
    options: &'static [&'static str],
    tags: &'static [&'static str],
    capabilities: &'static [&'static str],
    /// What it can reach, as the permission shown before installing.
    reaches: (&'static str, &'static str),
    key: Option<Key>,
    tools: &'static [(&'static str, &'static str)],
}

const SERVERS: &[Server] = &[
    Server {
        id: "mcp:playwright",
        name: "Playwright",
        summary: "Drive a real browser through its accessibility tree.",
        description: "Microsoft's Playwright server lets agents open pages, click, type and read what a page shows, without needing a vision model.",
        icon: "panels-top-left",
        accent: "#2ead33",
        publisher: "Microsoft",
        repository: "microsoft/playwright-mcp",
        package: "@playwright/mcp",
        version: "0.0.88",
        options: &[],
        tags: &["browser", "testing", "automation"],
        capabilities: &["Browser control", "Page snapshots", "Forms"],
        reaches: (
            "Browser control",
            "Opens a browser on this machine and acts on the pages it visits.",
        ),
        key: None,
        tools: &[
            ("browser_click", "Click an element on the page."),
            ("browser_fill_form", "Fill in several form fields."),
            ("browser_console_messages", "Read the console of the page."),
        ],
    },
    Server {
        id: "mcp:context7",
        name: "Context7",
        summary: "Current documentation and examples for the libraries you use.",
        description: "Context7 finds a library and returns its documentation for the version at hand, so agents do not write code from memory.",
        icon: "file-text",
        accent: "#10b981",
        publisher: "Upstash",
        repository: "upstash/context7",
        package: "@upstash/context7-mcp",
        version: "4.9.22",
        options: &[],
        tags: &["documentation", "libraries", "developer tools"],
        capabilities: &["Library lookup", "Documentation"],
        reaches: (
            "Network access",
            "Sends the library names and questions to Context7.",
        ),
        key: None,
        tools: &[
            ("resolve-library-id", "Find a library by name."),
            ("query-docs", "Ask a library's documentation."),
        ],
    },
    Server {
        id: "mcp:chrome-devtools",
        name: "Chrome DevTools",
        summary: "Inspect, debug and measure pages in Chrome.",
        description: "The Chrome DevTools server gives agents the browser's own tools: pages, input, console, network and performance traces. Its usage statistics are turned off.",
        icon: "bug",
        accent: "#4285f4",
        publisher: "Google Chrome",
        repository: "ChromeDevTools/chrome-devtools-mcp",
        package: "chrome-devtools-mcp",
        version: "1.17.0",
        options: &["--no-usage-statistics", "--no-performance-crux"],
        tags: &["browser", "debugging", "performance"],
        capabilities: &["Debugging", "Performance traces", "Network"],
        reaches: (
            "Browser control",
            "Opens Chrome on this machine and can read everything in the pages it visits.",
        ),
        key: None,
        tools: &[
            ("list_pages", "List the open pages."),
            ("click", "Click an element on the page."),
            ("fill_form", "Fill in several form fields."),
        ],
    },
    Server {
        id: "mcp:firecrawl",
        name: "Firecrawl",
        summary: "Search the web and turn pages into clean text.",
        description: "Firecrawl searches, scrapes and crawls websites and returns content that agents can read.",
        icon: "scan-search",
        accent: "#f97316",
        publisher: "Firecrawl",
        repository: "firecrawl/firecrawl-mcp-server",
        package: "firecrawl-mcp",
        version: "3.47.0",
        options: &[],
        tags: &["web", "search", "scraping"],
        capabilities: &["Scraping", "Crawling", "Web search"],
        reaches: (
            "Network access",
            "Sends the addresses and searches to Firecrawl with your key.",
        ),
        key: Some(Key {
            name: "FIRECRAWL_API_KEY",
            label: "Firecrawl API key",
            hint: "From your Firecrawl account.",
            placeholder: "fc-…",
        }),
        tools: &[
            ("firecrawl_scrape", "Read one page."),
            ("firecrawl_map", "List the pages of a site."),
            ("firecrawl_crawl", "Read many pages of a site."),
            ("firecrawl_search", "Search the web."),
        ],
    },
    Server {
        id: "mcp:exa",
        name: "Exa",
        summary: "Web search made for agents, with the page contents.",
        description: "Exa searches the web and fetches the pages it finds.",
        icon: "scan-search",
        accent: "#1f40ed",
        publisher: "Exa",
        repository: "exa-labs/exa-mcp-server",
        package: "exa-mcp-server",
        version: "3.7.0",
        options: &[],
        tags: &["web", "search", "research"],
        capabilities: &["Web search", "Page contents"],
        reaches: ("Network access", "Sends the searches to Exa with your key."),
        key: Some(Key {
            name: "EXA_API_KEY",
            label: "Exa API key",
            hint: "From the Exa dashboard.",
            placeholder: "Exa API key",
        }),
        tools: &[
            ("web_search_exa", "Search the web."),
            ("web_fetch_exa", "Read a page."),
        ],
    },
    Server {
        id: "mcp:tavily",
        name: "Tavily",
        summary: "Web search and extraction for research tasks.",
        description: "Tavily searches the web in real time and extracts the contents of the pages it finds.",
        icon: "scan-search",
        accent: "#468bff",
        publisher: "Tavily",
        repository: "tavily-ai/tavily-mcp",
        package: "tavily-mcp",
        version: "0.2.22",
        options: &[],
        tags: &["web", "search", "research"],
        capabilities: &["Web search", "Extraction"],
        reaches: (
            "Network access",
            "Sends the searches to Tavily with your key.",
        ),
        key: Some(Key {
            name: "TAVILY_API_KEY",
            label: "Tavily API key",
            hint: "From your Tavily account.",
            placeholder: "tvly-…",
        }),
        tools: &[
            ("tavily-search", "Search the web."),
            ("tavily-extract", "Read the contents of pages."),
        ],
    },
    Server {
        id: "mcp:brave-search",
        name: "Brave Search",
        summary: "Web results from Brave's own index.",
        description: "Brave's server searches the web with the Brave Search API and can summarize what it finds.",
        icon: "scan-search",
        accent: "#fb542b",
        publisher: "Brave",
        repository: "brave/brave-search-mcp-server",
        package: "@brave/brave-search-mcp-server",
        version: "2.2.0",
        options: &[],
        tags: &["web", "search"],
        capabilities: &["Web search", "Summaries"],
        reaches: (
            "Network access",
            "Sends the searches to Brave with your key.",
        ),
        key: Some(Key {
            name: "BRAVE_API_KEY",
            label: "Brave Search API key",
            hint: "From the Brave Search API dashboard.",
            placeholder: "Brave API key",
        }),
        tools: &[
            ("brave_web_search", "Search the web."),
            ("brave_summarizer", "Summarize a search."),
        ],
    },
    Server {
        id: "mcp:notion",
        name: "Notion MCP",
        summary: "Read and edit the Notion pages you share with it.",
        description: "Notion's server lets agents find, read and change pages and databases that your Notion integration can see.",
        icon: "notebook",
        accent: "#a3a3a3",
        publisher: "Notion",
        repository: "makenotion/notion-mcp-server",
        package: "@notionhq/notion-mcp-server",
        version: "2.7.0",
        options: &[],
        tags: &["notion", "documentation", "knowledge"],
        capabilities: &["Pages", "Databases"],
        reaches: (
            "Notion content",
            "Reads and changes what the integration has been given.",
        ),
        key: Some(Key {
            name: "NOTION_TOKEN",
            label: "Notion integration token",
            hint: "From an integration in your Notion workspace.",
            placeholder: "ntn_…",
        }),
        tools: &[
            ("query-data-source", "Query a database."),
            ("retrieve-a-data-source", "Read the fields of a database."),
            ("move-page", "Move a page."),
        ],
    },
    Server {
        id: "mcp:apify",
        name: "Apify",
        summary: "Run ready-made scrapers and automations.",
        description: "Apify's server finds and runs the Actors of the Apify store and returns their results.",
        icon: "workflow",
        accent: "#97d700",
        publisher: "Apify",
        repository: "apify/apify-mcp-server",
        package: "@apify/actors-mcp-server",
        version: "0.25.3",
        options: &[],
        tags: &["web", "scraping", "automation"],
        capabilities: &["Actors", "Datasets"],
        reaches: (
            "Runs on your account",
            "Actors run on Apify with your token and can use paid credit.",
        ),
        key: Some(Key {
            name: "APIFY_TOKEN",
            label: "Apify API token",
            hint: "From the settings of your Apify account.",
            placeholder: "apify_api_…",
        }),
        tools: &[
            ("search-actors", "Find an Actor."),
            ("call-actor", "Run an Actor."),
            ("get-dataset-items", "Read the results of a run."),
        ],
    },
    Server {
        id: "mcp:mongodb",
        name: "MongoDB",
        summary: "Look into a MongoDB database, read-only.",
        description: "MongoDB's server lets agents read schemas, indexes and documents. It is started read-only and without telemetry.",
        icon: "layers",
        accent: "#00ed64",
        publisher: "MongoDB",
        repository: "mongodb-js/mongodb-mcp-server",
        package: "mongodb-mcp-server",
        version: "3.6.0",
        options: &["--readOnly", "--telemetry", "disabled"],
        tags: &["database", "mongodb"],
        capabilities: &["Schemas", "Queries", "Indexes"],
        reaches: (
            "Database access",
            "Reads everything the connection string has access to.",
        ),
        key: Some(Key {
            name: "MDB_MCP_CONNECTION_STRING",
            label: "MongoDB connection string",
            hint: "Use an account that can only read.",
            placeholder: "mongodb+srv://…",
        }),
        tools: &[
            ("collection-schema", "Describe a collection."),
            ("collection-indexes", "List the indexes of a collection."),
            ("db-stats", "Read the statistics of a database."),
        ],
    },
    Server {
        id: "mcp:kubernetes",
        name: "Kubernetes",
        summary: "See what runs in your cluster, read-only.",
        description: "This server talks to the Kubernetes API with your kubeconfig and shows namespaces, events and nodes. It is started read-only.",
        icon: "network",
        accent: "#326ce5",
        publisher: "Containers",
        repository: "containers/kubernetes-mcp-server",
        package: "kubernetes-mcp-server",
        version: "0.2.0",
        options: &["--read-only"],
        tags: &["kubernetes", "infrastructure"],
        capabilities: &["Namespaces", "Events", "Nodes"],
        reaches: (
            "Cluster access",
            "Uses the kubeconfig of this machine, with all it may read.",
        ),
        key: None,
        tools: &[
            ("namespaces_list", "List the namespaces."),
            ("events_list", "List recent events."),
            ("nodes_log", "Read the log of a node."),
        ],
    },
    Server {
        id: "mcp:antv-chart",
        name: "AntV Chart",
        summary: "Draw charts and diagrams from data.",
        description: "AntV's server turns data into bar, line, area and many other charts. The charts are drawn by AntV's online service.",
        icon: "clipboard-list",
        accent: "#8b5cf6",
        publisher: "AntV",
        repository: "antvis/mcp-server-chart",
        package: "@antv/mcp-server-chart",
        version: "0.9.10",
        options: &[],
        tags: &["charts", "data"],
        capabilities: &["Charts", "Diagrams"],
        reaches: (
            "Network access",
            "Sends the data of each chart to AntV's service, which draws it.",
        ),
        key: None,
        tools: &[
            ("generate_bar_chart", "Draw a bar chart."),
            ("generate_line_chart", "Draw a line chart."),
            ("generate_flow_diagram", "Draw a flow diagram."),
        ],
    },
];

fn item(server: &Server) -> Value {
    let url = format!("https://github.com/{}", server.repository);
    let compatibility = mcp_compatibility();
    let package = format!("{}@{}", server.package, server.version);
    let args: Vec<&str> = ["-y", &package]
        .into_iter()
        .chain(server.options.iter().copied())
        .collect();
    let keys: Vec<Value> = (server.key.iter())
        .map(|key| {
            json!({
                "key": key.name,
                "label": key.label,
                "description": key.hint,
                "secret": true,
                "required": true,
                "placeholder": key.placeholder,
            })
        })
        .collect();
    let tools: Vec<Value> = (server.tools.iter())
        .map(|(name, description)| json!({ "name": name, "description": description }))
        .collect();
    let needs = match &server.key {
        Some(key) => format!("Requires Node.js and npx, and a {}.", key.label),
        None => "Requires Node.js and npx. No credentials are required.".to_owned(),
    };
    mcp(json!({
        "id": server.id,
        "name": server.name,
        "summary": server.summary,
        "description": server.description,
        "icon": server.icon,
        "accent": server.accent,
        "publisher": server.publisher,
        "version": server.version,
        "sourceUrl": url,
        "repositoryUrl": url,
        "updatedAt": null,
        "tags": server.tags,
        "capabilities": server.capabilities,
        "compatibility": {
            "platforms": compatibility.platforms,
            "harnesses": compatibility.harnesses,
            "notes": compatibility.notes,
        },
        "permissions": [{
            "id": format!("{}:access", server.id),
            "label": server.reaches.0,
            "description": server.reaches.1,
            "sensitive": true,
        }],
        "mcp": {
            "transport": "stdio",
            "command": "npx",
            "args": args,
            "url": null,
            "requiredEnv": keys,
            "tools": tools,
            "installInstructions": needs,
            "repositoryUrl": url,
        },
    }))
}

pub fn items() -> Vec<Value> {
    SERVERS.iter().map(item).collect()
}

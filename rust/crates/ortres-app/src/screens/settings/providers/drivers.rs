//! The harnesses this app can set up and the settings each one has: `providerClients.ts` and the
//! settings schemas of `packages/contracts/src/settings.ts` and `packages/provider-*`.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    Text,
    /// Kept in the server's secret store; the app only learns that a value is saved.
    Secret,
    Select(&'static [(&'static str, &'static str)]),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConfigField {
    pub key: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub placeholder: &'static str,
    pub control: Control,
    /// An emptied field is stored as empty instead of being removed.
    pub persist_empty: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EnvironmentField {
    pub name: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub placeholder: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Driver {
    pub kind: &'static str,
    pub label: &'static str,
    pub badge: Option<&'static str>,
    /// Offered at once in the add dialog; the others wait behind "Show more".
    pub featured: bool,
    /// Has a slot of its own before anyone adds an instance.
    pub has_default: bool,
    pub fields: &'static [ConfigField],
    pub environment: &'static [EnvironmentField],
    pub model_placeholder: &'static str,
}

const fn text(
    key: &'static str,
    label: &'static str,
    description: &'static str,
    placeholder: &'static str,
) -> ConfigField {
    ConfigField {
        key,
        label,
        description,
        placeholder,
        control: Control::Text,
        persist_empty: false,
    }
}

const fn select(
    key: &'static str,
    label: &'static str,
    description: &'static str,
    options: &'static [(&'static str, &'static str)],
) -> ConfigField {
    ConfigField {
        control: Control::Select(options),
        ..text(key, label, description, "")
    }
}

const fn secret(key: &'static str, label: &'static str, description: &'static str) -> ConfigField {
    ConfigField {
        control: Control::Secret,
        ..text(key, label, description, "Optional")
    }
}

const TOOL_PROFILE: ConfigField = select(
    "toolProfile",
    "T3 tools",
    "Lean offers only orchestration, thread, project and worktree tools, which leaves more context for local models.",
    &[("auto", "Automatic"), ("full", "Full"), ("lean", "Lean")],
);

const BASE: Driver = Driver {
    kind: "",
    label: "",
    badge: None,
    featured: true,
    has_default: true,
    fields: &[],
    environment: &[],
    model_placeholder: "model-slug",
};

pub const ACP_REGISTRY: &str = "acpRegistry";

/// In the order the web app lists them: harnesses that can run local models come first.
pub const DRIVERS: &[Driver] = &[
    Driver {
        kind: "pi",
        label: "Pi",
        model_placeholder: "anthropic/claude-sonnet-5",
        fields: &[
            text(
                "binaryPath",
                "Binary path",
                "Path to the Pi coding agent binary.",
                "pi",
            ),
            text(
                "launchArgs",
                "Launch arguments",
                "Additional CLI arguments passed to pi --mode rpc on session start.",
                "",
            ),
            TOOL_PROFILE,
        ],
        ..BASE
    },
    Driver {
        kind: "omp",
        label: "OMP",
        model_placeholder: "anthropic/claude-sonnet-5",
        fields: &[
            text(
                "binaryPath",
                "Binary path",
                "Path to the Oh My Pi (omp) coding agent binary.",
                "omp",
            ),
            text(
                "launchArgs",
                "Launch arguments",
                "Additional CLI arguments passed to omp --mode rpc on session start.",
                "",
            ),
            TOOL_PROFILE,
        ],
        ..BASE
    },
    Driver {
        kind: "opencode",
        label: "OpenCode",
        model_placeholder: "openai/gpt-5",
        fields: &[
            text(
                "binaryPath",
                "Binary path",
                "Path to the OpenCode binary.",
                "opencode",
            ),
            text(
                "serverUrl",
                "Server URL",
                "Leave blank to let Ortres spawn the server when needed.",
                "http://127.0.0.1:4096",
            ),
            secret(
                "serverPassword",
                "Server password",
                "Stored separately on the host.",
            ),
        ],
        ..BASE
    },
    Driver {
        kind: "noname",
        label: "NoName",
        featured: false,
        fields: &[text(
            "serverUrl",
            "Server URL",
            "Where NoName runs, as seen from this machine. Blank uses port 8890 here.",
            "http://127.0.0.1:8890",
        )],
        ..BASE
    },
    Driver {
        kind: "codex",
        label: "Codex",
        model_placeholder: "gpt-6.7-codex-ultra-preview",
        fields: &[
            text(
                "binaryPath",
                "Binary path",
                "Path to the Codex binary used by this instance.",
                "codex",
            ),
            text(
                "homePath",
                "CODEX_HOME path",
                "Custom Codex home and config directory.",
                "~/.codex",
            ),
            text(
                "shadowHomePath",
                "Shadow home path",
                "Account-specific Codex home. Keeps auth.json separate while sharing state from CODEX_HOME.",
                "~/.codex-t3/personal",
            ),
            text(
                "launchArgs",
                "Launch arguments",
                "Additional CLI arguments passed to codex app-server on session start.",
                "",
            ),
        ],
        ..BASE
    },
    Driver {
        kind: "claudeAgent",
        label: "Claude",
        model_placeholder: "claude-sonnet-5",
        fields: &[
            text(
                "binaryPath",
                "Binary path",
                "Path to the Claude binary used by this instance.",
                "claude",
            ),
            text(
                "homePath",
                "CLAUDE_CONFIG_DIR path",
                "Custom Claude home and config directory. Keeps .claude.json and .claude separate.",
                "~/.claude",
            ),
            text(
                "autoCompactWindow",
                "Auto-compact after",
                "Compact after 100,000 to 1,000,000 tokens. Leave empty to use Claude's default.",
                "e.g. 300000",
            ),
            select(
                "idleCompaction",
                "Compact idle threads",
                "When to compact an idle thread over 200,000 tokens: after you return, just before its prompt cache expires, or never. Overrides the default in Providers > Advanced.",
                &[
                    ("default", "Use default"),
                    ("onReturn", "When you return"),
                    ("beforeCacheExpires", "Before the cache expires (beta)"),
                    ("off", "Never"),
                ],
            ),
            text(
                "launchArgs",
                "Launch arguments",
                "Additional CLI arguments passed on session start.",
                "e.g. --chrome",
            ),
        ],
        ..BASE
    },
    Driver {
        kind: "cursor",
        label: "Cursor",
        model_placeholder: "claude-sonnet-4-6",
        environment: &[EnvironmentField {
            name: "CURSOR_API_KEY",
            label: "Cursor API key",
            description: "Optional. Overrides browser sign-in for this provider.",
            placeholder: "Paste API key",
        }],
        ..BASE
    },
    Driver {
        kind: "grok",
        label: "Grok",
        fields: &[text(
            "binaryPath",
            "Binary path",
            "Path to the Grok CLI binary.",
            "grok",
        )],
        ..BASE
    },
    Driver {
        kind: "fx",
        label: "fx",
        featured: false,
        fields: &[text(
            "binaryPath",
            "Binary path",
            "Path to the fx binary. All fx instances on this machine share its fx login.",
            "fx",
        )],
        ..BASE
    },
    Driver {
        kind: "antigravity",
        label: "Antigravity",
        fields: &[
            select(
                "authMethod",
                "Sign-in method",
                "Google accounts use your subscription; API keys and Agent Platform bill usage.",
                &[
                    ("oauth-personal", "Google account"),
                    ("oauth-business", "Gemini Enterprise"),
                    ("gemini-api-key", "Gemini API key"),
                    ("agent-platform", "Agent Platform (Vertex AI)"),
                ],
            ),
            secret(
                "apiKey",
                "API key",
                "Gemini or Vertex AI express key. Stored separately on the host.",
            ),
            text(
                "gcpProject",
                "GCP project",
                "Required for Gemini Enterprise. Agent Platform uses it when no API key is set.",
                "my-project-id",
            ),
            text(
                "gcpLocation",
                "GCP location",
                "Region for Gemini Enterprise or Agent Platform.",
                "us-central1",
            ),
            ConfigField {
                persist_empty: true,
                ..text(
                    "binaryPath",
                    "Binary path",
                    "Custom ACP executable. Leave empty to select automatically.",
                    "Automatic",
                )
            },
        ],
        ..BASE
    },
    Driver {
        kind: "kiro",
        label: "Kiro",
        badge: Some("Early Access"),
        featured: false,
        fields: &[text(
            "binaryPath",
            "Binary path",
            "Path to the Kiro CLI binary.",
            "kiro-cli",
        )],
        environment: &[EnvironmentField {
            name: "KIRO_API_KEY",
            label: "Kiro API key",
            description: "Optional. Signs in without `kiro-cli login` (Kiro Pro and above).",
            placeholder: "Paste API key",
        }],
        ..BASE
    },
    Driver {
        kind: "muse",
        label: "Muse Code",
        fields: &[text(
            "binaryPath",
            "Binary path",
            "Path to the Muse Code binary on this environment. Sign in with muse login on that host.",
            "muse",
        )],
        ..BASE
    },
    Driver {
        kind: ACP_REGISTRY,
        label: "ACP Registry",
        has_default: false,
        fields: &[
            select(
                "source",
                "ACP source",
                "",
                &[
                    ("registry", "ACP Registry"),
                    ("local", "Local command"),
                    ("m3-native", "M3 Native (bundled agent host)"),
                ],
            ),
            ConfigField {
                persist_empty: true,
                ..text(
                    "agentId",
                    "Registry agent ID",
                    "Agent identifier from the official ACP Registry, for example 'devin'.",
                    "devin",
                )
            },
            select(
                "thinking",
                "Thinking effort (Cline)",
                "Passed to Cline as --thinking. Reconnect the agent after changing it; other ACP agents ignore this setting.",
                &[
                    ("", "Default"),
                    ("none", "None"),
                    ("low", "Low"),
                    ("medium", "Medium"),
                    ("high", "High"),
                    ("xhigh", "Extra high"),
                ],
            ),
            text(
                "commandPath",
                "Executable override",
                "Executable on this environment. For registry agents, this overrides the distribution executable while keeping its arguments and environment.",
                "Registry default",
            ),
            text(
                "authMethodId",
                "Authentication method",
                "Optional ACP authentication method ID. By default, the first agent-managed method is selected.",
                "auto",
            ),
        ],
        ..BASE
    },
];

const LOCAL_ACP_EXECUTABLE: ConfigField = text(
    "commandPath",
    "Executable",
    "Executable name or path on this environment.",
    "e.g. dsh",
);

pub fn driver(kind: &str) -> Option<&'static Driver> {
    DRIVERS.iter().find(|driver| driver.kind == kind)
}

/// `deriveProviderSettingsFields`: a local ACP command only has its source and its executable.
pub fn config_fields(driver: &Driver, config: &serde_json::Value) -> Vec<ConfigField> {
    let local = driver.kind == ACP_REGISTRY
        && config.get("source").and_then(serde_json::Value::as_str) == Some("local");
    driver
        .fields
        .iter()
        .filter(|field| !local || matches!(field.key, "source" | "commandPath"))
        .map(|field| match field.key {
            "commandPath" if local => LOCAL_ACP_EXECUTABLE,
            _ => *field,
        })
        .collect()
}

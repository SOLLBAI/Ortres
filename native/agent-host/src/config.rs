//! Host configuration. Values come from the environment, from an optional JSON
//! file passed with `--config`, and per session from `_meta.m3` on
//! `session/new` / `session/load`. API keys are never printed: `Debug` redacts
//! them and error paths run through [`redact`].

use std::path::PathBuf;

use serde::Deserialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderKind {
    /// OpenAI-compatible `/chat/completions` (tokenrouter, OpenRouter, Kilo Gateway, ...).
    OpenAi,
    /// Anthropic Messages API.
    Anthropic,
}

#[derive(Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct LlmOverrides {
    pub provider: Option<ProviderKind>,
    pub base_url: Option<String>,
    pub model: Option<String>,
    pub api_key: Option<String>,
    pub max_tokens: Option<u32>,
}

#[derive(Clone)]
pub struct LlmConfig {
    pub provider: ProviderKind,
    pub base_url: String,
    pub model: String,
    pub api_key: Option<String>,
    pub max_tokens: u32,
}

impl std::fmt::Debug for LlmConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LlmConfig")
            .field("provider", &self.provider)
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .field("max_tokens", &self.max_tokens)
            .finish()
    }
}

impl LlmConfig {
    pub fn with_overrides(&self, o: &LlmOverrides) -> LlmConfig {
        let provider = o.provider.unwrap_or(self.provider);
        let provider_changed = provider != self.provider;
        LlmConfig {
            provider,
            base_url: o.base_url.clone().unwrap_or_else(|| {
                if provider_changed {
                    default_base_url(provider).to_string()
                } else {
                    self.base_url.clone()
                }
            }),
            model: o.model.clone().unwrap_or_else(|| self.model.clone()),
            api_key: o.api_key.clone().or_else(|| self.api_key.clone()),
            max_tokens: o.max_tokens.unwrap_or(self.max_tokens),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Config {
    pub llm: LlmConfig,
    pub db_path: PathBuf,
    /// Global cap on concurrently running shell commands.
    pub shell_concurrency: usize,
    /// Memory cap per shell command tree (Job Object / RLIMIT_AS), in bytes.
    pub shell_memory_limit: u64,
    pub shell_timeout_secs: u64,
    /// Estimated-token count past which history is compacted.
    pub compact_threshold_tokens: usize,
    /// Messages kept verbatim after a compaction.
    pub compact_keep_messages: usize,
    /// Minimum interval between coalesced text updates.
    pub coalesce_ms: u64,
    pub max_turns: usize,
    pub system_prompt: String,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct FileConfig {
    llm: LlmOverrides,
    db_path: Option<PathBuf>,
    shell_concurrency: Option<usize>,
    shell_memory_limit_mb: Option<u64>,
    shell_timeout_secs: Option<u64>,
    compact_threshold_tokens: Option<usize>,
    compact_keep_messages: Option<usize>,
    coalesce_ms: Option<u64>,
    max_turns: Option<usize>,
    system_prompt: Option<String>,
}

pub fn default_base_url(p: ProviderKind) -> &'static str {
    match p {
        ProviderKind::OpenAi => "https://api.openai.com/v1",
        ProviderKind::Anthropic => "https://api.anthropic.com",
    }
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

fn env_parse<T: std::str::FromStr>(name: &str) -> Option<T> {
    env(name).and_then(|v| v.parse().ok())
}

pub const DEFAULT_SYSTEM_PROMPT: &str = "You are M3, a coding agent running inside M3 Code. \
You work in the session's working directory using the provided tools (read, write, edit, list, glob, grep, shell, \
and any MCP tools). Prefer small, verifiable steps. Paths are relative to the working directory unless absolute.";

impl Config {
    /// Environment first, then `--config <file>` values override it.
    pub fn load(config_file: Option<&std::path::Path>) -> anyhow::Result<Config> {
        let file: FileConfig = match config_file {
            Some(p) => serde_json::from_slice(&std::fs::read(p)?)?,
            None => FileConfig::default(),
        };
        let provider = match env("M3_AGENT_PROVIDER").as_deref() {
            Some("anthropic") => ProviderKind::Anthropic,
            Some("openai") | None => {
                if env("M3_AGENT_PROVIDER").is_none()
                    && env("ANTHROPIC_API_KEY").is_some()
                    && env("OPENAI_API_KEY").is_none()
                {
                    ProviderKind::Anthropic
                } else {
                    ProviderKind::OpenAi
                }
            }
            Some(other) => {
                anyhow::bail!("unknown M3_AGENT_PROVIDER '{other}' (expected openai or anthropic)")
            }
        };
        let api_key = env("M3_AGENT_API_KEY").or_else(|| match provider {
            ProviderKind::OpenAi => env("OPENAI_API_KEY").or_else(|| env("OPENROUTER_API_KEY")),
            ProviderKind::Anthropic => env("ANTHROPIC_API_KEY"),
        });
        let base = LlmConfig {
            provider,
            base_url: env("M3_AGENT_BASE_URL")
                .unwrap_or_else(|| default_base_url(provider).to_string()),
            model: env("M3_AGENT_MODEL").unwrap_or_else(|| match provider {
                ProviderKind::OpenAi => "gpt-5".to_string(),
                ProviderKind::Anthropic => "claude-sonnet-5-5".to_string(),
            }),
            api_key,
            max_tokens: env_parse("M3_AGENT_MAX_TOKENS").unwrap_or(8192),
        };
        let llm = base.with_overrides(&file.llm);
        let db_path = file
            .db_path
            .or_else(|| env("M3_AGENT_DB").map(PathBuf::from))
            .unwrap_or_else(default_db_path);
        Ok(Config {
            llm,
            db_path,
            shell_concurrency: file
                .shell_concurrency
                .or_else(|| env_parse("M3_AGENT_SHELL_CONCURRENCY"))
                .unwrap_or(10)
                .max(1),
            shell_memory_limit: file
                .shell_memory_limit_mb
                .or_else(|| env_parse("M3_AGENT_SHELL_MEMORY_MB"))
                .unwrap_or(1536)
                * 1024
                * 1024,
            shell_timeout_secs: file
                .shell_timeout_secs
                .or_else(|| env_parse("M3_AGENT_SHELL_TIMEOUT_SECS"))
                .unwrap_or(120),
            compact_threshold_tokens: file
                .compact_threshold_tokens
                .or_else(|| env_parse("M3_AGENT_COMPACT_TOKENS"))
                .unwrap_or(100_000),
            compact_keep_messages: file
                .compact_keep_messages
                .or_else(|| env_parse("M3_AGENT_COMPACT_KEEP"))
                .unwrap_or(6),
            coalesce_ms: file
                .coalesce_ms
                .or_else(|| env_parse("M3_AGENT_COALESCE_MS"))
                .unwrap_or(50)
                .max(50),
            max_turns: file
                .max_turns
                .or_else(|| env_parse("M3_AGENT_MAX_TURNS"))
                .unwrap_or(50),
            system_prompt: file
                .system_prompt
                .unwrap_or_else(|| DEFAULT_SYSTEM_PROMPT.to_string()),
        })
    }
}

fn default_db_path() -> PathBuf {
    let home = env("M3_AGENT_HOME")
        .map(PathBuf::from)
        .or_else(|| {
            env("USERPROFILE")
                .or_else(|| env("HOME"))
                .map(|h| PathBuf::from(h).join(".m3").join("agent-host"))
        })
        .unwrap_or_else(|| std::env::temp_dir().join("m3-agent-host"));
    home.join("sessions.sqlite")
}

/// Remove any occurrence of `secret` from `text` before it is logged or sent to the client.
pub fn redact(text: &str, secret: Option<&str>) -> String {
    match secret {
        Some(s) if s.len() >= 4 => text.replace(s, "<redacted>"),
        _ => text.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_never_prints_key() {
        let c = LlmConfig {
            provider: ProviderKind::OpenAi,
            base_url: "http://x".into(),
            model: "m".into(),
            api_key: Some("sk-very-secret".into()),
            max_tokens: 1,
        };
        assert!(!format!("{c:?}").contains("sk-very-secret"));
        assert_eq!(
            redact("bad key sk-very-secret", c.api_key.as_deref()),
            "bad key <redacted>"
        );
    }
}

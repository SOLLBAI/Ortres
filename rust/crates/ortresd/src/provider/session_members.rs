//! What a running session and a client ask of a provider instance beside its adapter: the members
//! `claudeSessions`, `antigravitySessions`, `cursorSessions`, `managedRuntime`, `resetCredit` and `snapshot.applyUsageLimits` of the
//! TypeScript `ProviderInstance`.

use std::sync::Arc;

use futures::future::BoxFuture;
use ortres_provider::claude_model_catalog::ClaudeModelCatalog;
use ortres_provider::provider_core::server_errors::ProviderDriverError;
use ortres_provider::provider_core::server_snapshot::ProviderUsageLimitsReport;
use ortres_provider::provider_cursor::server_driver::CursorSessions;
use serde::Deserialize;
use serde_json::Value;

use super::claude_code_model_routes::ReportedModel;
use super::drivers::codex_managed_provider::ResolveManagedRuntime;
use crate::reset_credit_coordinator::ProviderConsumeResetCreditOutcome;

pub type ApplyUsageLimits =
    Arc<dyn Fn(ProviderUsageLimitsReport) -> BoxFuture<'static, ()> + Send + Sync>;

#[derive(Clone, Default)]
pub struct SessionMembers {
    pub apply_usage_limits: Option<ApplyUsageLimits>,
    pub antigravity: Option<AntigravitySessions>,
    pub claude: Option<ClaudeSessions>,
    pub cursor: Option<CursorSessions>,
    /// Of a Codex whose sign-in Ortres manages.
    pub managed_runtime: Option<ResolveManagedRuntime>,
    /// Only in a server without Node, for an instance that starts a program of the user's or a
    /// JavaScript SDK.
    pub missing_node: Option<MissingNode>,
    pub reset_credit: Option<ResetCredit>,
}

/// Says that the Node which the instance needs is not there, if that is so now.
pub type MissingNode = Arc<dyn Fn() -> BoxFuture<'static, Option<String>> + Send + Sync>;

/// `antigravitySessions`, as `orchestrationAntigravity` asks for it. Can answer with the key and the
/// environment of the instance: never logged.
pub type AntigravitySessions =
    Arc<dyn Fn(AntigravitySessionRequest) -> BoxFuture<'static, Value> + Send + Sync>;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum AntigravitySessionRequest {
    Launch,
    ProcessRefusal,
    DefaultModel,
    SupportsNativeGoals,
    AuthRequired,
    Started {
        cwd: String,
        started: StartedAntigravity,
    },
    ConfigOptions {
        config_options: Vec<Value>,
    },
    AvailableCommands {
        cwd: String,
        commands: Vec<Value>,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartedAntigravity {
    pub initialize_result: Value,
    pub session_setup_result: Value,
}

/// The catalog, and the name of the overage bucket that the last status check saw.
pub type ReadSessionCatalog =
    Arc<dyn Fn() -> BoxFuture<'static, (ClaudeModelCatalog, Option<String>)> + Send + Sync>;

/// `claudeSessions`.
#[derive(Clone)]
pub struct ClaudeSessions {
    pub catalog: ReadSessionCatalog,
    /// Waits for the first status check of the instance.
    pub reported_models:
        Arc<dyn Fn(Option<String>) -> BoxFuture<'static, Vec<ReportedModel>> + Send + Sync>,
    /// Takes the folder of a session that started.
    pub started: Arc<dyn Fn(String) + Send + Sync>,
}

/// The two halves of a redemption around the claim itself.
#[derive(Clone)]
pub struct ResetCredit {
    /// A `ResetCreditClaim`, or null without a credit. Can hold the environment of a program:
    /// never logged.
    pub claim: Arc<dyn Fn(Option<String>) -> BoxFuture<'static, Value> + Send + Sync>,
    pub confirm: Arc<
        dyn Fn(ProviderConsumeResetCreditOutcome) -> BoxFuture<'static, ConfirmResult>
            + Send
            + Sync,
    >,
}

pub type ConfirmResult = Result<(), ProviderDriverError>;

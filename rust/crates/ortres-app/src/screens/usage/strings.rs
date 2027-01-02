//! Copy for the Usage page, copied verbatim from the web app:
//! `UsagePage.tsx`, `UsageProviderChart.tsx`, `UsageLocalCompute.tsx`, `UsageLimits.tsx`,
//! `UsageModelDialog.tsx`, `usageShortcuts.ts`, `usageBreakdown.ts`, `usageProviders.ts`,
//! `packages/client-runtime/src/state/inferencePresentation.ts` and `usageFormatCopy.ts`.

pub const USAGE: &str = "Usage";
pub const USAGE_BREADCRUMB: &str = "Usage breadcrumb";
pub const USAGE_PERIOD: &str = "Usage period";
pub const USAGE_METRIC: &str = "Usage metric";
pub const REFRESH_USAGE: &str = "Refresh usage";
pub const REFRESH_LIMITS: &str = "Refresh limits";
pub const REFRESHING: &str = "Refreshing…";
pub const SCANNING: &str = "Scanning…";
pub const CONNECTING: &str = "Connecting…";
pub const READY: &str = "Ready";
pub const UNAVAILABLE: &str = "Unavailable";
pub const UPDATE_REQUIRED: &str = "Update required";
pub const ENVIRONMENT_STATUS_READY: &str = "environment usage status";
pub const SOME_ENVIRONMENTS_FAILED: &str = "Some environments could not report usage";
pub const COULD_NOT_REPORT_USAGE: &str = "This environment could not report usage.";
pub const NO_ENVIRONMENTS_CONNECTED: &str = "No environments connected.";
pub const TOTALS_PARTIAL: &str = "Totals are partial while selected environments scan.";
pub const COVERAGE_DUPLICATES: &str =
    "Counted once across environments sharing a transcript directory: {sources}";
pub const ENVIRONMENT_ERROR: &str = "{environment}: {error}";
pub const ALL_ENVIRONMENTS: &str = "All environments";
pub const ALL_PROVIDERS: &str = "All providers";
pub const NO_PROVIDERS: &str = "No providers";
pub const MODEL_PRICES: &str = "Model prices";
pub const CONNECT_ENV_LIMITS: &str = "Connect an environment to see limits.";
pub const CONNECT_ENV_USAGE: &str = "Connect an environment to see usage.";
pub const SELECT_ENV_LIMITS: &str = "Select an environment to see limits.";
pub const SELECT_ENV_USAGE: &str = "Select an environment to see usage.";

pub const COST: &str = "Cost";
pub const TOKENS: &str = "Tokens";
pub const LIMITS: &str = "Limits";
pub const PAST_24H: &str = "Past 24h";
pub const SEVEN_DAYS: &str = "7 days";
pub const THIRTY_DAYS: &str = "30 days";
pub const NINETY_DAYS: &str = "90 days";

pub const DAILY_COST: &str = "Daily cost";
pub const DAILY_PROCESSED_TOKENS: &str = "Daily processed tokens";
pub const HOURLY_COST: &str = "Hourly cost";
pub const HOURLY_PROCESSED_TOKENS: &str = "Hourly processed tokens";
pub const DAILY_COST_BY_PROVIDER: &str = "Daily cost by provider";
pub const DAILY_PROCESSED_TOKENS_BY_PROVIDER: &str = "Daily processed tokens by provider";
pub const HOURLY_COST_BY_PROVIDER: &str = "Hourly cost by provider";
pub const HOURLY_PROCESSED_TOKENS_BY_PROVIDER: &str = "Hourly processed tokens by provider";
pub const DAY: &str = "Day";
pub const HOUR: &str = "Hour";

pub const API_ESTIMATE: &str = "API estimate";
pub const API_ESTIMATE_EXCLUDES: &str = "API estimate excludes {percent} unpriced records.";
pub const UNPRICED_USAGE_DETAILS: &str = "Unpriced usage details";
pub const CHATGPT_SHARED_USAGE: &str = "ChatGPT shared usage";
pub const SESSIONS_ONE: &str = "{formatted} session";
pub const SESSIONS_OTHER: &str = "{formatted} sessions";
pub const SHARE_OF_COST: &str = "{share} of cost · {tokens} tokens";
pub const SHARE_OF_TOKENS: &str = "{share} of tokens · {cost}";
pub const TOTALS: &str = "Totals";
pub const PROCESSED_TOKENS: &str = "Processed tokens";
pub const CACHED_INPUT: &str = "Cached input";
pub const UNCACHED_INPUT: &str = "Uncached input";
pub const OUTPUT: &str = "Output";
pub const CACHE_SAVINGS: &str = "Cache savings";
pub const CACHE_SAVINGS_PARTIAL: &str = "{amount} (partial)";
pub const TOKENS_BY_TYPE: &str = "Tokens by type";
pub const COST_BY_TYPE: &str = "Cost by type";
pub const COST_BY_SPEED: &str = "Cost by speed";
pub const INPUT: &str = "Input";
pub const CACHE_READ: &str = "Cache read";
pub const CACHE_WRITE: &str = "Cache write";
pub const OTHER: &str = "Other";
pub const STANDARD: &str = "Standard";
pub const FAST: &str = "Fast";
pub const ULTRAFAST: &str = "Ultrafast";
pub const BREAKDOWN: &str = "Breakdown";
pub const MODEL: &str = "Model";
pub const USAGE_BREAKDOWN: &str = "Usage breakdown";
pub const USAGE_BREAKDOWN_BY_TIME: &str = "Usage breakdown by time";
pub const SHARE: &str = "Share";
pub const NO_ACTIVITY: &str = "No activity in this window.";
pub const TOTAL: &str = "Total";
pub const ESTIMATED_API_SPEND: &str = "Estimated equivalent API spend";
pub const LOCAL: &str = "Local";
pub const UNPRICED: &str = "Unpriced";
pub const CACHE_HIT: &str = "Cache hit";
pub const PER_MILLION_TOKENS: &str = "Per 1M tokens";
pub const SHARE_OF_COST_DIALOG: &str = "{share} of cost";
pub const TOKENS_UNPRICED: &str = "{tokens} tokens have no known price";

pub const LOCAL_COMPUTE: &str = "Local compute";
pub const LOCAL_COMPUTE_PERIOD: &str = "Local compute period";
pub const LOCAL_COMPUTE_BY_SERVER_MODEL: &str = "Local compute by server and model";
pub const LOCAL_COMPUTE_CANNOT_READ: &str = "This connection cannot read local compute usage.";
pub const LOCAL_COMPUTE_ENV_FAILED: &str = "This environment could not report local compute usage.";
pub const LOADING: &str = "Loading…";
pub const NO_LOCAL_REQUESTS: &str = "No requests through T3 in the last {window}.";
pub const SERVER_MODEL: &str = "Server · model";
pub const REQUESTS_FAILED: &str = "Requests (failed)";
pub const PROMPT: &str = "Prompt";
pub const CACHED: &str = "Cached";
pub const TTFT: &str = "TTFT p50 / p95";
pub const DECODE: &str = "Decode p50";
pub const QUEUE_WAIT: &str = "Queue wait p50 / p95";
pub const BY_PURPOSE_BELOW: &str = "By purpose below";
pub const LOCAL_COMPUTE_FOOTNOTE: &str =
    "Measured by T3's gateway; tools calling your server directly are not counted.";
pub const PURPOSE_CHAT: &str = "Chat";
pub const PURPOSE_SCHEDULED: &str = "Scheduled";
pub const PURPOSE_BACKGROUND: &str = "Background";
pub const WINDOW_24_HOURS: &str = "24 hours";
pub const WINDOW_7_DAYS: &str = "7 days";

pub const REMAINING_LEFT: &str = "{remaining}% left";
pub const RESETS_AT: &str = "Resets {resetsAt}";
pub const ON_PACE: &str = "On pace with the window";
pub const AHEAD_OF_PACE: &str = "Ahead of pace: spending faster than the window elapses";
pub const UNDER_PACE: &str = "Under pace: headroom left for the rest of the window";
pub const COULD_NOT_USE_RESET: &str = "Could not use the reset credit.";
pub const NO_RESET_CREDIT: &str = "No reset credit left.";
pub const NOTHING_TO_RESET: &str = "Nothing to reset right now.";
pub const RESET_APPLIED: &str = "Reset applied. Your windows have cleared.";
pub const CREDIT_REDEEMED: &str = "That credit was already redeemed.";
pub const USING: &str = "Using…";

pub const PROVIDER_PI: &str = "Pi";
pub const PROVIDER_OMP: &str = "OMP";
pub const PROVIDER_OPENCODE: &str = "OpenCode";
pub const PROVIDER_CODEX: &str = "Codex";
pub const PROVIDER_CLAUDE: &str = "Claude Code";
pub const PROVIDER_GROK: &str = "Grok Build";
pub const PROVIDER_CURSOR: &str = "Cursor";
pub const PROVIDER_ANTIGRAVITY: &str = "Antigravity";
pub const PROVIDER_MUSE: &str = "Muse Code";
pub const PROVIDER_KILO: &str = "Kilo Code";

pub const SET_PRICE: &str = "Set price";
pub const PREMIUM: &str = "Premium {amount}";

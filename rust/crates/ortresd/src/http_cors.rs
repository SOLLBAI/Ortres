#![allow(dead_code)]

//! Browser CORS constants ported from `apps/server/src/httpCors.ts`.

pub const BROWSER_API_CORS_ALLOWED_METHODS: &[&str] = &["GET", "POST", "OPTIONS"];

pub const BROWSER_API_CORS_ALLOWED_HEADERS: &[&str] = &[
    "authorization",
    "b3",
    "traceparent",
    "content-type",
    "dpop",
    "x-t3-orchestration-protocol",
];

pub const DESKTOP_RENDERER_ORIGINS: &[&str] = &["t3code://app", "t3code-dev://app"];

pub const MCP_HTTP_PATH: &str = "/mcp";

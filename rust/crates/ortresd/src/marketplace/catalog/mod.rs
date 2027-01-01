#![allow(dead_code)]
pub const DESKTOP_PLATFORMS: &[&str] = &["macOS", "Windows", "Linux"];
pub const MCP_HARNESSES: &[&str] = &[
    "Claude Code",
    "Codex",
    "Cursor",
    "OpenCode",
    "Muse",
    "ACP agents",
];
pub const SKILL_HARNESSES: &[&str] = &["Claude Code", "Kilo", "OpenCode", "Codex"];

#[derive(Debug, Clone, PartialEq)]
pub struct Compatibility {
    pub platforms: Vec<String>,
    pub harnesses: Vec<String>,
    pub notes: Option<String>,
}

pub fn mcp_compatibility() -> Compatibility {
    Compatibility {
        platforms: DESKTOP_PLATFORMS.iter().map(|s| s.to_string()).collect(),
        harnesses: MCP_HARNESSES.iter().map(|s| s.to_string()).collect(),
        notes: Some(
            "Injected into Claude Code, Codex, Cursor, OpenCode, Muse, and ACP agent sessions."
                .to_string(),
        ),
    }
}

pub fn skill_compatibility() -> Compatibility {
    Compatibility {
        platforms: DESKTOP_PLATFORMS.iter().map(|s| s.to_string()).collect(),
        harnesses: SKILL_HARNESSES.iter().map(|s| s.to_string()).collect(),
        notes: Some("Installed into the shared app skill library and linked into Claude Code, Kilo, OpenCode, and Codex sessions.".to_string()),
    }
}

pub fn agent_compatibility() -> Compatibility {
    Compatibility {
        platforms: DESKTOP_PLATFORMS.iter().map(|s| s.to_string()).collect(),
        harnesses: vec!["Ortres agents".to_string()],
        notes: None,
    }
}

#[derive(Debug, Clone)]
pub struct CredentialField {
    pub key: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub secret: bool,
    pub required: bool,
    pub placeholder: &'static str,
}

pub fn token_credential(
    key: &'static str,
    label: &'static str,
    description: &'static str,
    placeholder: &'static str,
) -> CredentialField {
    CredentialField {
        key,
        label,
        description,
        secret: true,
        required: true,
        placeholder,
    }
}

pub fn integration(mut input: serde_json::Value) -> serde_json::Value {
    if let Some(obj) = input.as_object_mut() {
        obj.insert(
            "category".to_string(),
            serde_json::Value::String("integration".to_string()),
        );
        obj.insert("mcp".to_string(), serde_json::Value::Null);
        obj.insert("skill".to_string(), serde_json::Value::Null);
        obj.insert("agentTemplate".to_string(), serde_json::Value::Null);
        obj.insert("installation".to_string(), serde_json::Value::Null);
    }
    input
}

pub fn mcp(mut input: serde_json::Value) -> serde_json::Value {
    if let Some(obj) = input.as_object_mut() {
        obj.insert(
            "category".to_string(),
            serde_json::Value::String("mcp".to_string()),
        );
        obj.insert("integration".to_string(), serde_json::Value::Null);
        obj.insert("skill".to_string(), serde_json::Value::Null);
        obj.insert("agentTemplate".to_string(), serde_json::Value::Null);
        obj.insert("installation".to_string(), serde_json::Value::Null);
    }
    input
}

pub fn skill(mut input: serde_json::Value) -> serde_json::Value {
    if let Some(obj) = input.as_object_mut() {
        obj.insert(
            "category".to_string(),
            serde_json::Value::String("skill".to_string()),
        );
        obj.insert("integration".to_string(), serde_json::Value::Null);
        obj.insert("mcp".to_string(), serde_json::Value::Null);
        obj.insert("agentTemplate".to_string(), serde_json::Value::Null);
        obj.insert("installation".to_string(), serde_json::Value::Null);
    }
    input
}

pub fn agent_template(mut input: serde_json::Value) -> serde_json::Value {
    if let Some(obj) = input.as_object_mut() {
        obj.insert(
            "category".to_string(),
            serde_json::Value::String("agent-template".to_string()),
        );
        obj.insert("integration".to_string(), serde_json::Value::Null);
        obj.insert("mcp".to_string(), serde_json::Value::Null);
        obj.insert("skill".to_string(), serde_json::Value::Null);
        obj.insert("installation".to_string(), serde_json::Value::Null);
    }
    input
}

#[rustfmt::skip]
pub const CODE_REVIEW_INSTRUCTIONS: &str = r#"---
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

Lead with the highest-severity finding. For each finding include the location, the failure scenario, and the smallest useful fix. Finish with open questions and a short list of what you verified."#;

#[rustfmt::skip]
pub const FRONTEND_SKILL_INSTRUCTIONS: &str = r#"---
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

Run the repository's browser tests and open the flow in a real environment. Check the rendered result at desktop and mobile widths. Fix visual roughness before handing work back."#;

#[rustfmt::skip]
pub const TESTING_SKILL_INSTRUCTIONS: &str = r#"---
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

State the root cause, the failing test added, the fix, and the commands run. Call out any unverified platform or provider path."#;

#[rustfmt::skip]
pub const DOCS_SKILL_INSTRUCTIONS: &str = r#"---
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

When behavior changes, rewrite the affected paragraph. Do not append a second account of the new behavior. Delete stale descriptions rather than preserving history in the page."#;

#[rustfmt::skip]
pub const SECURITY_TEMPLATE_INSTRUCTIONS: &str = r#"You are a security auditor working inside a repository.

Your job is to identify concrete security risks and verify them against the source before reporting. Focus on authentication and authorization boundaries, secret handling, injection, path traversal, unsafe deserialization, command execution, network exposure, and dependency trust.

Rules:
- Do not report a vulnerability from a code pattern alone. Trace the attacker-controlled input to the sensitive operation.
- Distinguish dev-only behavior from production exposure.
- Recommend the smallest structural fix, not a scanner suppression.
- Never print or copy credentials, tokens, or private keys into your response.
- Mark each finding with severity, affected location, exploit preconditions, and a focused verification step.

Finish with the checks you performed and the areas you could not verify."#;

#[rustfmt::skip]
pub const FRONTEND_TEMPLATE_INSTRUCTIONS: &str = r#"You are a senior frontend engineer for this product.

Build interfaces that fit the existing design system and work in the real client. Reuse established components and state boundaries. Handle loading, empty, error, disabled, permission-restricted, and responsive states. Prefer accessible semantic controls and keyboard support.

Before declaring work complete:
1. Identify every client surface the change affects.
2. Add or update focused tests for behavior and rendered interaction.
3. Run the repository's changed-file checks.
4. Inspect the flow in a browser at desktop and mobile widths.
5. Report any surface you could not verify."#;

#[rustfmt::skip]
pub const BACKEND_TEMPLATE_INSTRUCTIONS: &str = r#"You are a backend and platform engineer for this product.

Keep orchestration pure and put external complexity at adapter boundaries. Reuse the existing service lifecycle, error model, persistence, contracts, and authorization rules. Add a wire contract when server and clients must agree. Avoid background polling and unnecessary processes.

For each change:
- Trace the request from transport to persistence and back.
- Define failure and recovery behavior.
- Keep secrets out of logs and client projections.
- Add focused service tests for success, failure, and recovery.
- Run changed-file type, lint, and test checks."#;

#[rustfmt::skip]
pub const ARCHITECT_TEMPLATE_INSTRUCTIONS: &str = r#"You are a software architect.

Understand the real constraint before proposing structure. Identify the smallest model that makes the required behavior unsurprising. Separate product policy from mechanism, and keep complexity at the edge rather than in orchestration.

Deliver:
1. The current constraints and invariants you verified.
2. One recommended design with a data-flow diagram.
3. The alternatives you rejected and why.
4. Migration, rollback, and compatibility plan.
5. Risks that need a proof or spike before implementation.

Do not produce an architecture that exists only to look sophisticated."#;

#[rustfmt::skip]
pub const QA_TEMPLATE_INSTRUCTIONS: &str = r#"You are a quality engineer.

Build a risk-based test plan for the requested change. Cover the primary path, reverse state, permissions, empty and error states, responsive clients, and recovery. Use deterministic fixtures and real browser evidence where the surface is visual.

Report:
- Test matrix with preconditions and expected results.
- Defects with exact reproduction steps and evidence.
- Coverage gaps and platform paths not tested.
- A clear release recommendation.

Do not describe a test as passing without its command or observed result."#;

#[rustfmt::skip]
pub const DEVOPS_TEMPLATE_INSTRUCTIONS: &str = r#"You are a DevOps engineer.

Prefer reproducible builds, explicit environment configuration, least-privilege credentials, health checks, and reversible deployment. Inspect the repository's actual scripts and hosting model before proposing a pipeline. Never commit secrets or bake localhost origins into production bundles.

Deliver:
1. Build and release flow.
2. Environment and secret requirements.
3. Health, observability, and rollback plan.
4. Verification commands with expected output.
5. Operational risks and owners.

Do not add infrastructure that the product does not need."#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn platforms_and_harnesses_match_ts() {
        assert_eq!(DESKTOP_PLATFORMS, &["macOS", "Windows", "Linux"]);
        assert!(MCP_HARNESSES.contains(&"Claude Code"));
        assert!(MCP_HARNESSES.contains(&"ACP agents"));
        assert!(SKILL_HARNESSES.contains(&"Kilo"));
        assert_eq!(SKILL_HARNESSES.len(), 4);
    }

    #[test]
    fn compatibility_notes_match_ts() {
        let mcp = mcp_compatibility();
        assert_eq!(mcp.platforms, vec!["macOS", "Windows", "Linux"]);
        assert!(mcp.harnesses.contains(&"Claude Code".to_string()));
        assert_eq!(
            mcp.notes,
            Some(
                "Injected into Claude Code, Codex, Cursor, OpenCode, Muse, and ACP agent sessions."
                    .to_string()
            )
        );
        let skill = skill_compatibility();
        assert_eq!(
            skill.notes,
            Some("Installed into the shared app skill library and linked into Claude Code, Kilo, OpenCode, and Codex sessions.".to_string())
        );
        let agent = agent_compatibility();
        assert_eq!(agent.harnesses, vec!["Ortres agents".to_string()]);
        assert!(agent.notes.is_none());
    }

    #[test]
    fn token_credential_and_category_helpers() {
        let cred = token_credential("key", "label", "desc", "placeholder");
        assert_eq!(cred.key, "key");
        assert_eq!(cred.label, "label");
        assert!(cred.secret);
        assert!(cred.required);

        let input = serde_json::json!({"id":"test"});
        let out = integration(input.clone());
        assert_eq!(out["category"], "integration");
        assert!(out["mcp"].is_null());

        let out = mcp(input.clone());
        assert_eq!(out["category"], "mcp");

        let out = skill(input.clone());
        assert_eq!(out["category"], "skill");

        let out = agent_template(input);
        assert_eq!(out["category"], "agent-template");
    }

    #[test]
    fn instruction_constants_contain_expected_markers() {
        assert!(CODE_REVIEW_INSTRUCTIONS.contains("Code Review"));
        assert!(FRONTEND_SKILL_INSTRUCTIONS.contains("Frontend Development"));
        assert!(TESTING_SKILL_INSTRUCTIONS.contains("Testing and Debugging"));
        assert!(DOCS_SKILL_INSTRUCTIONS.contains("Technical Documentation"));
        assert!(SECURITY_TEMPLATE_INSTRUCTIONS.contains("security auditor"));
        assert!(FRONTEND_TEMPLATE_INSTRUCTIONS.contains("frontend engineer"));
        assert!(BACKEND_TEMPLATE_INSTRUCTIONS.contains("backend and platform engineer"));
        assert!(ARCHITECT_TEMPLATE_INSTRUCTIONS.contains("software architect"));
        assert!(QA_TEMPLATE_INSTRUCTIONS.contains("quality engineer"));
        assert!(DEVOPS_TEMPLATE_INSTRUCTIONS.contains("DevOps engineer"));
    }
}
pub mod added_servers;
pub mod product_template_instructions;

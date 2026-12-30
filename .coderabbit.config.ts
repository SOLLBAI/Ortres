import { defineConfig, type CodeRabbitContext } from "@coderabbitai/config";

const UNGATED_AUTHORS = new Set(["OWNER", "MEMBER", "COLLABORATOR"]);
const isGated = ({ pr }: CodeRabbitContext) => !UNGATED_AUTHORS.has(pr?.authorAssociation ?? "");

const DOC_RULES = [
  {
    files: "docs/internals/01_architecture.md",
    applyTo:
      "{rust/crates/ortresd/src,rust/crates/ortres-orchestration/src,packages/contracts/src,apps/desktop/src/snapShot}/**/*.{ts,rs}",
    instructions:
      "Hold changed code to the architectural boundaries in docs/internals/01_architecture.md.",
  },
  {
    files: "docs/internals/02_effect-services.md",
    applyTo: "{{apps,packages,infra}/**/*.ts,rust/crates/ortresd/src/**/*.rs}",
    instructions: "Hold changed code to the rules in docs/internals/02_effect-services.md.",
  },
  {
    files: "docs/internals/03_providers.md",
    applyTo:
      "{packages/provider-*,rust/crates/ortres-provider/src,rust/crates/ortresd/src/provider,rust/crates/ortresd/src/orchestrator_runtime}/**/*.{ts,json,rs}",
    instructions:
      "Hold provider changes to docs/internals/03_providers.md, including strict ACP spec compliance for non-first-party agents and bumping updatedAt on model-manifest.json edits.",
  },
  {
    files: "docs/internals/04_environment-auth.md",
    applyTo: "rust/crates/ortresd/src/{auth,mcp,guest,assets,workspace}/**/*.rs",
    instructions:
      "Hold auth, MCP, guest link, and filesystem boundary changes to docs/internals/04_environment-auth.md.",
  },
  {
    files: "docs/internals/05_remote.md",
    applyTo:
      "{rust/crates/ortresd/src/{peer,environment},packages/ssh,packages/tailscale,apps/desktop/src/preview,apps/desktop/src/ssh}/**/*.{ts,rs}",
    instructions:
      "Hold remote route, peer link, SSH, and preview tunnel changes to docs/internals/05_remote.md.",
  },
  {
    files: "docs/internals/06_t3-connect.md",
    applyTo: "{infra/relay/src,rust/crates/ortresd/src/cloud}/**/*.{ts,rs}",
    instructions: "Hold relay and T3 Connect changes to docs/internals/06_t3-connect.md.",
  },
  {
    files: "SECURITY.md",
    applyTo:
      "{rust/crates/ortresd/src/{auth,mcp,guest,assets,peer,cloud,policy},infra/relay/src}/**/*.{ts,rs}",
    instructions:
      "Check security boundary changes against the trust model and real-finding criteria in SECURITY.md.",
  },
  {
    files: "docs/internals/07_server-updates.md",
    applyTo:
      "{rust/crates/ortresd/src/{service_launcher,desktop_update}/**,rust/crates/ortresd/src/command_line/service_launcher.rs,rust/crates/ortresd/src/cloud/service_selection_lock.rs,rust/crates/ortres-orchestration/src/{provider_runtime_recovery_service,restart_continuation}/**}",
    instructions:
      "Hold update, rollback, and restart-recovery changes to docs/internals/07_server-updates.md.",
  },
  {
    files: "docs/internals/09_connection-runtime.md",
    applyTo: "packages/client-runtime/src/**/*.ts",
    instructions:
      "Hold connection, sync, and cache changes to docs/internals/09_connection-runtime.md.",
  },
  {
    files: "docs/internals/10_web-ui.md",
    applyTo: "apps/web/src/**/*.{tsx,css}",
    instructions: "Hold changed code to the rules in docs/internals/10_web-ui.md.",
  },
  {
    files: "docs/internals/11_mobile-layout.md",
    applyTo: "apps/mobile/src/**/*.{ts,tsx}",
    instructions: "Hold mobile layout and pane changes to docs/internals/11_mobile-layout.md.",
  },
  {
    files: "docs/internals/12_mobile-navigation.md",
    applyTo: "apps/mobile/{src,modules}/**/*.{ts,tsx,swift,kt}",
    instructions:
      "Hold mobile navigation, native header, and media presentation changes to docs/internals/12_mobile-navigation.md.",
  },
  {
    files: "docs/internals/13_mobile-development.md",
    applyTo: "apps/mobile/{src/lib,modules,scripts}/**/*.{ts,tsx,mts}",
    instructions:
      "Hold mobile HMR, native module, and React Compiler changes to docs/internals/13_mobile-development.md.",
  },
  {
    files: "docs/internals/14_i18n.md",
    applyTo:
      "{apps/web/src,apps/mobile/src,apps/desktop/src,packages/client-runtime/src,packages/shared/src}/**/*.{ts,tsx}",
    instructions:
      "Hold user-facing copy and translations to the rules in docs/internals/14_i18n.md.",
  },
  {
    files: "docs/internals/15_testing.md",
    applyTo: "{apps,packages,infra}/**/*.{ts,tsx}",
    path: "**/*.test.*",
    instructions:
      "Hold changed tests to the rules in docs/internals/15_testing.md. Request tests only as those rules allow.",
  },
  {
    files: "docs/internals/16_performance-regressions.md",
    applyTo:
      "{rust/crates/ortres-orchestration/src,rust/crates/ortres-store/src,rust/crates/ortresd/src,apps/mobile/src}/**/*.{ts,tsx,rs}",
    instructions:
      "Hold wire payload, indexing, and mobile animation changes to docs/internals/16_performance-regressions.md.",
  },
  {
    files: "docs/internals/17_scripts.md",
    applyTo: "{scripts,apps/*/scripts,packages/*/scripts,infra/*/scripts}/**/*.{ts,mts}",
    instructions:
      "Hold repository and package scripts to docs/internals/17_scripts.md: use Effect, effect/cli, NodeServices, and NodeRuntime.runMain rather than raw node:fs, node:child_process, or hand-rolled process.argv parsing.",
  },
  {
    files: "AGENTS.md",
    applyTo: "docs/internals/**/*.md",
    instructions:
      "Hold internal doc edits to the Documentation rules in AGENTS.md: keep only durable architectural decisions, trust boundaries, conventions, and cross-cutting traps. Flag single-feature walkthroughs, field/method catalogs, exact constants/timeouts/migration numbers, and PR appends.",
  },
] as const;

export default defineConfig((ctx) => ({
  reviews: {
    high_level_summary: false,
    review_status: false,
    request_changes_workflow: false,
    allow_author_approval: !isGated(ctx),
    auto_review: {
      enabled: true,
    },
    pre_merge_checks: {
      docstrings: { mode: "off" },
      override_requested_reviewers_only: isGated(ctx),
    },
    path_filters: ["!.repos/**"],
    path_instructions: DOC_RULES.map((rule) => ({
      path: "path" in rule ? rule.path : rule.applyTo,
      instructions: rule.instructions,
    })),
  },
  knowledge_base: {
    code_guidelines: {
      filePatterns: DOC_RULES.map(({ files, applyTo }) => ({ files, applyTo })),
    },
  },
}));

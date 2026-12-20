# 2273 X686 provider-grok skills.ts analysis

Source: `packages/provider-grok/src/server/skills.ts` (143 lines).
Target: `rust/crates/ortres-provider/src/provider_grok/server_skills.rs` (note: manager message said `ortres-provider-grok/src/skills.rs`, but the crate layout uses `ortres-provider/src/provider_grok/` and the issue names `server_skills.rs`; `server_probe_environment.rs` is already there).

## Dependency status

| Dependency | Status | Notes |
|---|---|---|
| #1925 X1076 grok probeEnvironment | Done/merged | PR #3229; `ortres-provider/src/provider_grok/server_probe_environment.rs` |
| #2120 X847 shell.ts 1–304 | Done/merged | PR #3184 |
| #2190 X850 shell.ts 927–1236 | Done/merged | — |
| #2188 X848 shell.ts 305–604 | **open (In review)** | PR #3181 merged, closesIssue true, issue not closed |
| #2189 X849 shell.ts 605–926 | **open (In progress)** | PR #3186 closed not merged; PR #3200 merged closesIssue false |
| #2191 X851 shell.ts 1237–1390 | **open (In review)** | PR #3189 merged, closesIssue true, issue not closed |

**Status: BLOCKED** by #2188, #2189, #2191 per the #967 rule. No Rust written.

Import gaps found while checking "already available" dependencies:
- `resolveSpawnCommand` (shell.ts line 1168) is not present in `rust/crates/ortres-shared/src/shell/` (also noted in #2265 analysis).
- `resolveProviderProbeTimeoutMs` and `spawnAndCollect` from `packages/provider-core/src/server/snapshotProbe.ts` were not found in the Rust tree (`ortres-provider`).
- `SKILL_MENTION_PATTERN` from `packages/shared/src/composerInlineTokens.ts` was not found in `ortres-shared`.
- `rust/crates/ortres-shared/src/shell/mod.rs` only wires `pub mod resolve_command_path;`.

## Breakdown (when unblocked)

Declarations in scope → Rust mapping:
- `GROK_SKILLS_PROBE_TIMEOUT_MS = 4_000`.
- `LEADING_SKILL_MENTION`: regex anchored at message start using `SKILL_MENTION_PATTERN.source`; `leadingGrokSkillMention(text)` returns `{ name, rest }` from `match[2]` and `text.slice(match[0].length)` (undefined when no match). Port needs the same mention tokenizer semantics as composer chips (`$25` is not a skill; leading whitespace allowed).
- `GrokSkillsProbeError`: tagged error `{ stage: "spawn"|"timeout"|"exit"|"decode", cwd?, exitCode?, cause? }`; message: `` `grok inspect --json` failed during {stage}{ for '<cwd>'}{ with exit code <n>}.``.
- `decodeGrokInspectSkills(stdout)`: JSON parse failure/object-null/skills-not-array → undefined; per entry object only, trimmed `name` and `source.path` required else skip; `enabled = record.userInvocable !== false`; optional trimmed `scope` from `source.type`, optional trimmed `description`; last duplicate name wins via Map set, output sorted by `name.localeCompare` (JS locale semantics differ from Rust `str` ordering — document ICU/locale comparator decision).
- `discoverGrokSkills(grokSettings, environment, cwd?)`: command = binaryPath || `"grok"`; environment via `grokProbeEnvironment`; resolve spawn command (`["inspect", "--json"]`, env probeEnvironment) then `spawnAndCollect`; spawn errors → stage `"spawn"` with cwd; timeout from `resolveProviderProbeTimeoutMs("grok", 4000, environment)` → stage `"timeout"`; non-zero exit → stage `"exit"` with exitCode; decode failure → stage `"decode"`; returns `ServerProviderSkill[]`.

## Tests (`packages/provider-grok/src/server/skills.test.ts`)

- discoverGrokSkills (6 cases): maps inspect entries sorted by name; disables skills CLI marks not user-invocable; skips entries missing name/path; rejects malformed/unexpected output as decode failure; spawns in configured cwd and rejects failed probe; disables Grok updater for probe without touching caller env.
- leadingGrokSkillMention (`it.each` parameterized cases around line 203): skill mention parsing semantics (leading whitespace, `$25` not a skill, rest slice).

TS it() blocks: 7 (one parameterized), Rust cases: 0 (blocked).

## Verify (after port)

```
cd rust
cargo fmt --check
cargo clippy --workspace -- -D warnings
cargo test -p ortres-provider
```

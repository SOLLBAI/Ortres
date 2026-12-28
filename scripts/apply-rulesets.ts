#!/usr/bin/env node
// @effect-diagnostics nodeBuiltinImport:off globalConsole:off - A maintainer script; synchronous Node APIs keep it small.
// Compares .github/rulesets/*.json with the rulesets GitHub holds for the repository. Prints the
// difference by default. `--apply` creates missing rulesets and updates changed ones; it never
// deletes a ruleset that exists only on GitHub. Reads and writes go through `gh api`.
//
// Usage: node scripts/apply-rulesets.ts [--repo owner/name] [--apply]
import * as NodeChildProcess from "node:child_process";
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";
import * as NodeURL from "node:url";

export interface Ruleset {
  readonly id?: number;
  readonly name: string;
  readonly target: string;
  readonly enforcement: string;
  readonly conditions: unknown;
  readonly bypass_actors: unknown;
  readonly rules: unknown;
}

export type Change =
  | { readonly kind: "create"; readonly name: string; readonly local: Ruleset }
  | {
      readonly kind: "update";
      readonly name: string;
      readonly id: number;
      readonly local: Ruleset;
      readonly fields: readonly string[];
    }
  | { readonly kind: "same"; readonly name: string }
  | { readonly kind: "remote-only"; readonly name: string; readonly id: number };

const COMPARED = ["target", "enforcement", "conditions", "bypass_actors", "rules"] as const;

// Key order in a JSON file or in an API answer must not count as a difference.
export function canonical(value: unknown): string {
  if (Array.isArray(value)) return `[${value.map(canonical).join(",")}]`;
  if (value !== null && typeof value === "object") {
    const entries = Object.entries(value as Record<string, unknown>).sort(([a], [b]) =>
      a < b ? -1 : a > b ? 1 : 0,
    );
    return `{${entries.map(([key, item]) => `${JSON.stringify(key)}:${canonical(item)}`).join(",")}}`;
  }
  return JSON.stringify(value) ?? "null";
}

export function diffRulesets(
  local: readonly Ruleset[],
  remote: readonly (Ruleset & { readonly id: number })[],
): Change[] {
  const remoteByName = new Map(remote.map((ruleset) => [ruleset.name, ruleset]));
  const localNames = new Set(local.map((ruleset) => ruleset.name));
  const changes: Change[] = local.map((ruleset): Change => {
    const found = remoteByName.get(ruleset.name);
    if (!found) return { kind: "create", name: ruleset.name, local: ruleset };
    const fields = COMPARED.filter((key) => canonical(ruleset[key]) !== canonical(found[key]));
    if (fields.length === 0) return { kind: "same", name: ruleset.name };
    return { kind: "update", name: ruleset.name, id: found.id, local: ruleset, fields };
  });
  for (const ruleset of remote) {
    if (!localNames.has(ruleset.name)) {
      changes.push({ kind: "remote-only", name: ruleset.name, id: ruleset.id });
    }
  }
  return changes;
}

export function describeChange(change: Change): string {
  switch (change.kind) {
    case "create":
      return `create    ${change.name}`;
    case "update":
      return `update    ${change.name} (differs in: ${change.fields.join(", ")})`;
    case "same":
      return `same      ${change.name}`;
    case "remote-only":
      return `remote    ${change.name} (only on GitHub, left alone)`;
  }
}

export function readLocalRulesets(directory: string): Ruleset[] {
  return NodeFS.readdirSync(directory)
    .filter((file) => file.endsWith(".json"))
    .sort()
    .map(
      (file) => JSON.parse(NodeFS.readFileSync(NodePath.join(directory, file), "utf8")) as Ruleset,
    );
}

// `gh api` answers the list without rules, so each ruleset is fetched by id.
export function parseRemoteList(
  listJson: string,
  detailJson: (id: number) => string,
): (Ruleset & { id: number })[] {
  const summaries = JSON.parse(listJson) as { id: number }[];
  return summaries.map((summary) => JSON.parse(detailJson(summary.id)) as Ruleset & { id: number });
}

function gh(args: readonly string[], input?: string): string {
  return NodeChildProcess.execFileSync("gh", ["api", ...args], {
    encoding: "utf8",
    input,
    stdio: [input === undefined ? "ignore" : "pipe", "pipe", "inherit"],
  });
}

function payload(ruleset: Ruleset): string {
  const { name, target, enforcement, conditions, bypass_actors, rules } = ruleset;
  return JSON.stringify({ name, target, enforcement, conditions, bypass_actors, rules });
}

function main(argv: readonly string[]): void {
  const repoIndex = argv.indexOf("--repo");
  const repo = repoIndex === -1 ? "SOLLBAI/Ortres" : (argv[repoIndex + 1] ?? "");
  if (!/^[\w.-]+\/[\w.-]+$/.test(repo)) throw new Error("--repo needs owner/name");
  const apply = argv.includes("--apply");
  const directory = NodePath.resolve(import.meta.dirname, "../.github/rulesets");
  const local = readLocalRulesets(directory);
  const remote = parseRemoteList(gh([`repos/${repo}/rulesets`]), (id) =>
    gh([`repos/${repo}/rulesets/${id}`]),
  );
  const changes = diffRulesets(local, remote);
  for (const change of changes) console.log(describeChange(change));
  if (!apply) {
    console.log("\nDry run: nothing was written. Pass --apply to create and update rulesets.");
    return;
  }
  for (const change of changes) {
    if (change.kind === "create") {
      gh([`repos/${repo}/rulesets`, "--method", "POST", "--input", "-"], payload(change.local));
    } else if (change.kind === "update") {
      gh(
        [`repos/${repo}/rulesets/${change.id}`, "--method", "PUT", "--input", "-"],
        payload(change.local),
      );
    }
  }
  console.log("Applied.");
}

if (
  process.argv[1] !== undefined &&
  import.meta.url === NodeURL.pathToFileURL(process.argv[1]).href
) {
  main(process.argv.slice(2));
}

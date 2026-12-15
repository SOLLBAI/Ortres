// @effect-diagnostics nodeBuiltinImport:off globalConsole:off - a one-shot CLI with no Effect runtime.
// Redacts proxy recordings for rust/fixtures/ws, joining the U+001E frame parts the server
// sends when the client connects with ?frameParts=1.
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";
import * as NodeUtil from "node:util";

import { redactFixtureLines } from "./lib/redact-fixture.ts";

const PART_PREFIX = "\u001e";

const USAGE =
  "node scripts/redact-fixtures.ts --in <dir with proxy .ndjson files> --out rust/fixtures/ws --home <your home dir>";

interface Line {
  readonly dir?: unknown;
  readonly t?: unknown;
  readonly msg?: unknown;
  readonly raw?: unknown;
}

function parseLine(line: string): Line | null {
  try {
    const value: unknown = JSON.parse(line);
    return value !== null && typeof value === "object" && !Array.isArray(value)
      ? (value as Line)
      : null;
  } catch {
    return null;
  }
}

function textOf(line: Line): string | undefined {
  if (typeof line.raw === "string") return line.raw;
  if (line.msg !== undefined) return JSON.stringify(line.msg);
  return undefined;
}

function joinedLine(t: number, text: string): string {
  try {
    const msg: unknown = JSON.parse(text);
    return JSON.stringify({ dir: "out", t, msg });
  } catch {
    return JSON.stringify({ dir: "out", t, raw: text });
  }
}

/** Joins each run of marked `out` parts with the `out` line that ends it. */
export function joinFrameParts(lines: readonly string[]): string[] {
  const joined: string[] = [];
  let pending: { text: string; t: number } | null = null;

  const flush = () => {
    if (pending === null) return;
    joined.push(JSON.stringify({ dir: "out", t: pending.t, raw: pending.text }));
    pending = null;
  };

  for (const line of lines) {
    const parsed = parseLine(line);
    if (parsed === null || parsed.dir !== "out") {
      flush();
      joined.push(line);
      continue;
    }
    const text = textOf(parsed);
    if (pending !== null) {
      if (text !== undefined && text.startsWith(PART_PREFIX)) {
        pending.text += text.slice(PART_PREFIX.length);
        continue;
      }
      const whole = pending.text + (text ?? "");
      joined.push(joinedLine(pending.t, whole));
      pending = null;
      continue;
    }
    if (text !== undefined && text.startsWith(PART_PREFIX)) {
      pending = {
        text: text.slice(PART_PREFIX.length),
        t: typeof parsed.t === "number" ? parsed.t : 0,
      };
      continue;
    }
    joined.push(line);
  }
  flush();
  return joined;
}

function readLines(file: string): string[] {
  return NodeFS.readFileSync(file, "utf8")
    .split(/\r?\n/)
    .filter((line) => line.length > 0);
}

function main(): void {
  const { values } = NodeUtil.parseArgs({
    options: {
      in: { type: "string" },
      out: { type: "string" },
      home: { type: "string" },
    },
    strict: true,
  });
  if (values.in === undefined || values.out === undefined || values.home === undefined) {
    throw new Error(`--in, --out and --home are required.\n${USAGE}`);
  }
  const inputDir = NodePath.resolve(values.in);
  const outputDir = NodePath.resolve(values.out);
  NodeFS.mkdirSync(outputDir, { recursive: true });

  const files = NodeFS.readdirSync(inputDir)
    .filter((name) => name.endsWith(".ndjson"))
    .sort((left, right) => left.localeCompare(right, undefined, { numeric: true }));
  for (const name of files) {
    const lines = readLines(NodePath.join(inputDir, name));
    const redacted = redactFixtureLines(joinFrameParts(lines), values.home);
    NodeFS.writeFileSync(NodePath.join(outputDir, name), `${redacted.join("\n")}\n`);
    console.log(`${name}: ${lines.length} lines in, ${redacted.length} lines out`);
  }
}

main();

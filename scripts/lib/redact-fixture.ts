const JWT = /^eyJ[A-Za-z0-9_-]*\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+$/;
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
const ISO_DATE_TIME = /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(\.\d+)?Z$/;

/**
 * Redacts one recorded `.ndjson` file: home paths, the machine name, extra words such as a
 * GitHub login, bearer and JWT tokens, UUIDs and ISO timestamps inside `msg`, and the frame's
 * relative time. Lines that are not JSON objects pass through unchanged.
 */
export function redactFixtureLines(
  lines: readonly string[],
  home: string,
  options: { readonly host?: string; readonly words?: readonly string[] } = {},
): string[] {
  const ids = new Map<string, number>();
  const homeVariants = new Set<string>();
  if (home !== "") {
    homeVariants.add(home);
    homeVariants.add(home.replaceAll("\\", "/"));
  }
  const variants = [...homeVariants].filter((variant) => variant !== "");
  const replacements = [
    ...(options.host ? [[anyCase(options.host), "<HOST>"] as const] : []),
    ...(options.words ?? [])
      .filter((word) => word !== "")
      .map((word) => [anyCase(word), "<REDACTED>"] as const),
  ];

  const redactString = (value: string): string => {
    let text = value;
    for (const variant of variants) text = text.split(variant).join("<HOME>");
    for (const [pattern, label] of replacements) text = text.replace(pattern, label);
    if (text.startsWith("Bearer ")) return "Bearer <TOKEN>";
    if (JWT.test(text)) return "<TOKEN>";
    if (UUID.test(text)) {
      const key = text.toLowerCase();
      const existing = ids.get(key);
      if (existing !== undefined) return `<ID:${existing}>`;
      const next = ids.size + 1;
      ids.set(key, next);
      return `<ID:${next}>`;
    }
    if (ISO_DATE_TIME.test(text)) return "<TIME>";
    return text;
  };

  const redactValue = (value: unknown): unknown => {
    if (typeof value === "string") return redactString(value);
    if (Array.isArray(value)) return value.map(redactValue);
    if (value !== null && typeof value === "object") {
      const redacted: Record<string, unknown> = {};
      for (const [key, entry] of Object.entries(value)) redacted[key] = redactValue(entry);
      return redacted;
    }
    return value;
  };

  return lines.map((line) => {
    let parsed: unknown;
    try {
      parsed = JSON.parse(line);
    } catch {
      return line;
    }
    if (parsed === null || typeof parsed !== "object" || Array.isArray(parsed)) return line;
    const record = parsed as Record<string, unknown>;
    if ("t" in record) record.t = 0;
    if ("msg" in record) record.msg = redactValue(record.msg);
    return JSON.stringify(record);
  });
}

function anyCase(text: string): RegExp {
  return new RegExp(text.replace(/[.*+?^${}()|[\]\\]/g, "\\$&"), "gi");
}

const PART_PREFIX = "\u001e";

function partText(line: string): string | null {
  let parsed: unknown;
  try {
    parsed = JSON.parse(line);
  } catch {
    return null;
  }
  if (parsed === null || typeof parsed !== "object" || Array.isArray(parsed)) return null;
  const record = parsed as Record<string, unknown>;
  if (record.dir !== "out") return null;
  if (typeof record.raw === "string") return record.raw;
  return record.msg === undefined ? null : JSON.stringify(record.msg);
}

/**
 * Joins each run of U+001E-marked `out` parts with the `out` line that ends it. Lines from
 * the other direction that arrive mid-run are written after the joined frame, in order.
 */
export function joinFrameParts(lines: readonly string[]): string[] {
  const joined: string[] = [];
  let pending: { text: string; t: unknown; held: string[] } | null = null;

  for (const line of lines) {
    const text = partText(line);
    if (pending === null) {
      if (text?.startsWith(PART_PREFIX)) {
        const t: unknown = (JSON.parse(line) as Record<string, unknown>).t;
        pending = { text: text.slice(PART_PREFIX.length), t, held: [] };
      } else {
        joined.push(line);
      }
      continue;
    }
    if (text === null) {
      pending.held.push(line);
      continue;
    }
    if (text.startsWith(PART_PREFIX)) {
      pending.text += text.slice(PART_PREFIX.length);
      continue;
    }
    joined.push(joinedFrame(pending.t, pending.text + text), ...pending.held);
    pending = null;
  }
  if (pending !== null) {
    joined.push(JSON.stringify({ dir: "out", t: pending.t, raw: pending.text }), ...pending.held);
  }
  return joined;
}

function joinedFrame(t: unknown, text: string): string {
  try {
    return JSON.stringify({ dir: "out", t, msg: JSON.parse(text) as unknown });
  } catch {
    return JSON.stringify({ dir: "out", t, raw: text });
  }
}

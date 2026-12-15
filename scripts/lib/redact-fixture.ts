const JWT = /^eyJ[A-Za-z0-9_-]*\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+$/;
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
const ISO_DATE_TIME = /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(\.\d+)?Z$/;

/**
 * Redacts one recorded `.ndjson` file: home paths, bearer and JWT tokens, UUIDs and ISO
 * timestamps inside `msg`, and the frame's relative time. Lines that are not JSON objects
 * pass through unchanged.
 */
export function redactFixtureLines(lines: readonly string[], home: string): string[] {
  const ids = new Map<string, number>();
  const homeVariants = new Set<string>();
  if (home !== "") {
    homeVariants.add(home);
    homeVariants.add(home.replaceAll("\\", "/"));
  }
  const variants = [...homeVariants].filter((variant) => variant !== "");

  const redactString = (value: string): string => {
    let text = value;
    for (const variant of variants) text = text.split(variant).join("<HOME>");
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

// Records Node's real `parseClaudeLine` for synthetic Claude Code transcript lines (no real
// transcript is read). Usage: ORTRES_SRC=file:///<checkout>/apps/server/src/ node record.mts > node.ndjson
// (run from a directory whose node_modules is the checkout's apps/server/node_modules).
const { parseClaudeLine } = await import(process.env.ORTRES_SRC + "provider/Drivers/claudeUsage.ts");

const ts = "2025-06-01T12:34:56.789Z";
const usage = {
  input_tokens: 10,
  cache_read_input_tokens: 200,
  cache_creation_input_tokens: 30,
  output_tokens: 40,
};
const base = (extra: Record<string, unknown> = {}, message: Record<string, unknown> = {}) => ({
  type: "assistant",
  timestamp: ts,
  requestId: "req_fake",
  sessionId: "sess-fake",
  message: { id: "msg_fake", model: "claude-fake-1", usage, ...message },
  ...extra,
});
const advisor = (extra: Record<string, unknown> = {}) => ({
  type: "advisor_message",
  model: "claude-advisor-fake",
  input_tokens: 5,
  output_tokens: 6,
  ...extra,
});
const cases: unknown[] = [
  base(),
  base({ costUSD: 0.1 }),
  base({ costUSD: 3 }),
  base({ costUSD: 1e-7 }),
  base({ costUSD: "0.5" }),
  base({ requestId: undefined }),
  base({ requestId: 7 }, { id: undefined }),
  base({ requestId: undefined }, { id: undefined }),
  base({ sessionId: undefined }),
  base({}, { model: "<synthetic>" }),
  base({}, { model: "" }),
  base({}, { model: undefined }),
  base({}, { model: 5 }),
  base({ type: "user" }),
  base({ timestamp: 1748781296789 }),
  base({ timestamp: undefined }),
  base({}, { usage: null }),
  base({}, { usage: undefined }),
  base({}, { usage: [] }),
  base({}, { usage: "x" }),
  base({ message: null }),
  base({ message: [] }),
  base({}, { usage: { input_tokens: 12.7, output_tokens: -3, cache_read_input_tokens: "5", cache_creation_input_tokens: 0 } }),
  base({}, { usage: { ...usage, speed: "fast" } }),
  base({}, { usage: { ...usage, speed: "FAST" } }),
  base({}, { usage: { ...usage, cache_creation: { ephemeral_1h_input_tokens: 25, ephemeral_5m_input_tokens: 5 } } }),
  base({}, { usage: { ...usage, cache_creation: { ephemeral_1h_input_tokens: 0 } } }),
  base({}, { usage: { ...usage, cache_creation: null } }),
  base({}, { usage: { ...usage, cache_creation: [] } }),
  base({}, { usage: { ...usage, speed: "fast", iterations: [advisor(), advisor({ model: "<synthetic>" }), advisor({ type: "message" }), null, 3, [], advisor({ model: undefined }), advisor({ cache_creation: { ephemeral_1h_input_tokens: 9 }, cache_read_input_tokens: 2.9 })] } }),
  base({ requestId: undefined }, { id: undefined, usage: { ...usage, iterations: [advisor()] } }),
  base({}, { usage: { ...usage, iterations: { 0: advisor() } } }),
  base({}, { usage: { ...usage, input_tokens: 9007199254740991 } }),
  base({ timestamp: "2024-02-29T23:59:59.999Z" }),
  base({ timestamp: "1970-01-01T00:00:00.000Z" }),
  null,
  [],
  "assistant",
  { type: "assistant" },
];
const lines = cases.map((value) => JSON.stringify(value));
lines.push('{"type":"assistant","timestamp":"2025-06-01T12:34:56.789Z","message":{"model":"claude-fake-1","usage":{"input_tokens":1}},"type":"user"}');
lines.push('{"type":"user","timestamp":"2025-06-01T12:34:56.789Z","message":{"model":"claude-fake-1","usage":{"input_tokens":1}},"type":"assistant"}');
lines.push('{"type":"assistant","timestamp":"2025-06-01T12:34:56.789Z","message":{"model":"claude-fake-1","usage":{"input_tokens":1.0e2,"output_tokens":2E1}},"costUSD":0.30000000000000004}');
lines.push('{"type":"assistant","timestamp":"2025-06-01T12:34:56.789Z","message":{"model":"claude-fake-\\u00e9","id":"m\\"1","usage":{}}}');
lines.push('{"type":"assistant","timestamp":"2025-06-01T12:34:56.789Z",');
lines.push("");
lines.push("not json");
lines.push(' {"type":"assistant","timestamp":"2025-06-01T12:34:56.789Z","message":{"model":"m","usage":{}}} ');
for (const line of lines) {
  console.log(JSON.stringify({ line, records: parseClaudeLine(line) }));
}

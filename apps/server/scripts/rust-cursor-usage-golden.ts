// @effect-diagnostics nodeBuiltinImport:off globalConsole:off - Records what the real reader of Cursor account usage makes of a made-up account, for ortresd without Node.
import { goldenHome } from "./rust-golden-home.ts";

import * as NodeCrypto from "node:crypto";
import * as NodeFS from "node:fs";
import * as NodePath from "node:path";

import * as PlatformCrypto from "@effect/platform-node/NodeCrypto";
import type { UsageRecord } from "@ortres/provider-core/server/usage";
import * as Effect from "effect/Effect";
import { HttpClient, HttpClientResponse } from "effect/http";

import { makeCursorAccountUsageReader } from "../../../packages/provider-cursor/src/server/accountUsage.ts";

const START = 1_780_000_000_000;
const UNTIL = START + 10_000_000;
const PATHS = {
  exchange: "/auth/exchange_user_api_key",
  teams: "/aiserver.v1.DashboardService/GetTeams",
  me: "/aiserver.v1.DashboardService/GetMe",
  usage: "/aiserver.v1.DashboardService/GetFilteredUsageEvents",
};

/** `count` copies of `event`, whose timestamps are START + from, START + from + 1 and so on. */
interface Run {
  readonly from: number;
  readonly count: number;
  readonly event: Record<string, unknown>;
}

interface Page {
  readonly status?: number;
  /** Beside the events of `runs`. */
  readonly fields?: Record<string, unknown>;
  readonly runs?: ReadonlyArray<Run>;
  /** The whole body instead. */
  readonly text?: string;
}

interface Case {
  readonly name: string;
  readonly since?: number;
  readonly until?: number;
  readonly claims?: unknown;
  /** Instead of a token made of `claims`. */
  readonly token?: string;
  readonly teams?: Page;
  readonly me?: Page;
  readonly exchange?: Page;
  /** By team, "" for the personal ones; a page not listed answers 500. */
  readonly usage: Readonly<Record<string, ReadonlyArray<Page>>>;
}

const used = (tokenUsage: Record<string, unknown>, rest: Record<string, unknown> = {}) => ({
  model: "gpt-5",
  tokenUsage,
  ...rest,
});
const plain = used({ inputTokens: 10, outputTokens: 5, totalCents: 1 });
const reordered = {
  tokenUsage: { totalCents: 1, outputTokens: 5, inputTokens: 10 },
  model: "gpt-5",
};
const events = (total: number | undefined, ...runs: Run[]): Page => ({
  fields: total === undefined ? {} : { totalUsageEventsCount: total },
  runs,
});
const run = (from: number, count: number, event: Record<string, unknown> = plain): Run => ({
  from,
  count,
  event,
});
const overlapping = (total: number | undefined) => [
  events(total, run(0, 1000)),
  events(total, run(999, 1000, reordered)),
  events(total, run(1999, 1)),
];
const single = (name: string, event: Record<string, unknown>): Case => ({
  name,
  usage: { "": [events(1, run(0, 1, event))] },
});
const answered = (name: string, page: Page): Case => ({ name, usage: { "": [page] } });

const cases: ReadonlyArray<Case> = [
  {
    name: "kinds of events",
    usage: {
      "": [
        events(
          11,
          run(0, 1, used({ inputTokens: 10.9, cacheReadTokens: 30, cacheWriteTokens: 2 })),
          run(1, 1, used({ outputTokens: 5, totalCents: 12.5 }, { conversationId: 'chat ü "1"' })),
          run(2, 2, used({ totalCents: 0 }, { model: "cursor-grok-4-thinking-high-fast" })),
          run(4, 1, { model: "gpt-5" }),
          run(5, 1, { model: "gpt-5", tokenUsage: null }),
          run(6, 1, used({}, { timestamp: START + 6.5, conversationId: 7 })),
          run(7, 1, used({}, { timestamp: ` ${START + 7} ` })),
          run(8, 1, used({}, { timestamp: "1.7800000000085e12" })),
          run(9, 1, used({}, { timestamp: String(START - 1) })),
          run(10, 1, used({ totalCents: 0.1234567 }, { timestamp: String(UNTIL + 1) })),
        ),
      ],
    },
  },
  {
    name: "equal events",
    usage: {
      "": [events(4, ...[0, 1, 2, 3].map(() => run(0, 1)))],
    },
  },
  {
    name: "teams beside personal history",
    teams: { text: JSON.stringify({ teams: [{ id: 7 }, { id: 8, name: "x" }, { id: 7 }] }) },
    usage: { "": [events(2, run(0, 2))], 7: [events(2, run(0, 2))], 8: [{ text: "{}" }] },
  },
  {
    name: "many pages",
    usage: {
      "": [0, 1, 2, 3, 4, 5, 6, 7]
        .map((page) => events(8001, run(page * 1000, 1000)))
        .concat(events(8001, run(8000, 1))),
    },
  },
  { name: "overlap the count proves", usage: { "": overlapping(2000) } },
  { name: "overlap the count refutes", usage: { "": overlapping(2001) } },
  { name: "overlap without a count", usage: { "": overlapping(undefined) } },
  {
    name: "surplus without an overlap",
    usage: { "": [events(1001, run(0, 1000)), events(1001, run(500, 1), run(1000, 1))] },
  },
  {
    name: "a full page before an empty one",
    usage: { "": [events(1000, run(0, 1000)), events(1000)] },
  },
  {
    name: "a count that changes",
    usage: { "": [events(1500, run(0, 1000)), events(1501, run(1000, 501))] },
  },
  { name: "fewer than counted", usage: { "": [events(101)] } },
  { name: "more than a page holds", usage: { "": [events(1001, run(0, 1001))] } },
  answered("nothing at all", { text: "{}" }),
  answered("only a count", { text: '{"totalUsageEventsCount":0}' }),
  answered("only a count of some", { text: '{"totalUsageEventsCount":3}' }),
  answered("a spelled-out count", {
    text: '{"totalUsageEventsCount":0.0,"usageEventsDisplay":[]}',
  }),
  answered("no count and no events", { text: '{"other":1}' }),
  answered("a count and something else", { text: '{"totalUsageEventsCount":0,"other":1}' }),
  answered("a negative count", { text: '{"totalUsageEventsCount":-1,"usageEventsDisplay":[]}' }),
  answered("a null count", { text: '{"totalUsageEventsCount":null,"usageEventsDisplay":[]}' }),
  answered("a list", { text: "[]" }),
  answered("an error envelope", { text: '{"message":"no","usageEventsDisplay":[]}' }),
  answered("not JSON", { text: "<html>" }),
  answered("an empty body", { text: "" }),
  answered("a server error", { status: 500, text: "{}" }),
  answered("a redirect", { status: 302, text: "{}" }),
  answered("signed out", { status: 401, text: "{}" }),
  answered("forbidden", { status: 403, text: "{}" }),
  {
    name: "signed out of a team",
    teams: { text: '{"teams":[{"id":7}]}' },
    usage: { "": [events(1, run(0, 1))], 7: [{ status: 401, text: "" }] },
  },
  single("negative tokens", used({ inputTokens: -1 })),
  single("tokens as text", used({ outputTokens: "5" })),
  single("null tokens", used({ outputTokens: null })),
  single("a blank time", used({}, { timestamp: " " })),
  single("a time that is no number", used({}, { timestamp: "soon" })),
  single("an infinite time", used({}, { timestamp: "Infinity" })),
  single("no model", used({}, { model: "" })),
  single("token usage that is no object", { model: "gpt-5", tokenUsage: "x" }),
  { name: "no user id", me: { text: "{}" }, usage: {} },
  { name: "a user id of 0", me: { text: '{"userId":0}' }, usage: {} },
  { name: "null teams", teams: { text: '{"teams":null}' }, usage: {} },
  { name: "a negative team", teams: { text: '{"teams":[{"id":-7}]}' }, usage: {} },
  { name: "a team error", teams: { text: '{"code":"internal"}' }, usage: {} },
  { name: "a refused membership", me: { status: 403, text: '{"userId":1}' }, usage: {} },
  { name: "a refused key", exchange: { status: 401, text: "{}" }, usage: {} },
  { name: "an empty token", token: "", usage: {} },
  { name: "a token of one part", token: "opaque", usage: {} },
  { name: "a token without a subject", claims: { exp: 1 }, usage: {} },
  { name: "claims that are a list", claims: ["sub"], usage: {} },
  {
    name: "an unusual subject",
    claims: { sub: "ü|demo", exp: "x" },
    usage: { "": [{ text: "{}" }] },
  },
  { name: "a window that ends first", since: 5, until: 4, usage: {} },
  { name: "a window before 1970", since: -1, usage: {} },
  { name: "a window with a fraction", since: START + 0.5, usage: { "": [events(2, run(0, 2))] } },
];

const eventsOf = (runs: ReadonlyArray<Run>) =>
  runs.flatMap(({ from, count, event }) =>
    Array.from({ length: count }, (_, index) => ({
      timestamp: String(START + from + index),
      ...event,
    })),
  );
const textOf = ({ fields, runs, text }: Page) =>
  text ?? JSON.stringify({ ...fields, usageEventsDisplay: eventsOf(runs ?? []) });

const sha256 = (text: string) => NodeCrypto.createHash("sha256").update(text).digest("hex");

const scopeOf = (body: string) => JSON.parse(body) as { teamId?: number; page?: number };
const tokenOf = (claims: unknown) =>
  `header.${Buffer.from(JSON.stringify(claims)).toString("base64url")}.signature`;
const exchanged = (accessToken: string): Page => ({ text: JSON.stringify({ accessToken }) });
const digestOf = (records: unknown) => sha256(JSON.stringify(records));

const record = Effect.fn("record")(function* (input: Case) {
  const claims = input.claims ?? { sub: "auth|demo", exp: 4_102_444_800 };
  const token = input.token ?? tokenOf(claims);
  const since = input.since ?? 0;
  const until = input.until ?? UNTIL;
  const pages: Record<string, Page> = {
    [PATHS.exchange]: input.exchange ?? exchanged(token),
    [PATHS.teams]: input.teams ?? { text: '{"teams":[]}' },
    [PATHS.me]: input.me ?? { text: '{"userId":42}' },
  };
  const requests: string[] = [];
  const client = HttpClient.make((request, url) =>
    Effect.sync(() => {
      const body =
        request.body._tag === "Uint8Array" ? new TextDecoder().decode(request.body.body) : "";
      requests.push(
        [
          request.method,
          url.pathname,
          request.headers.authorization,
          request.headers["connect-protocol-version"] ?? "",
          body,
        ].join(" "),
      );
      const { teamId = "", page = 0 } = scopeOf(body);
      const answer = pages[url.pathname] ??
        input.usage[teamId]?.[page - 1] ?? { status: 500, text: "" };
      return HttpClientResponse.fromWeb(
        request,
        new Response(textOf(answer), { status: answer.status ?? 200 }),
      );
    }),
  );
  return yield* Effect.gen(function* () {
    const read = yield* makeCursorAccountUsageReader;
    const result = yield* read({ kind: "apiKey", apiKey: "key" }, since, until);
    const records = result.records.map((entry: UsageRecord) => [
      entry.provider,
      entry.timestampMs,
      entry.model,
      entry.rateModel ?? null,
      entry.sessionId,
      entry.totals.uncachedInputTokens,
      entry.totals.cachedInputTokens,
      entry.totals.cacheCreationTokens,
      entry.totals.outputTokens,
      entry.totals.reasoningTokens,
      entry.reportedCostUsd,
      entry.speed,
      entry.dedupeKey ?? null,
    ]);
    return {
      name: input.name,
      since,
      until,
      pages,
      usage: input.usage,
      node: {
        accountKey: result.accountKey,
        missing: result.missing,
        error: result.error,
        count: records.length,
        records: records.length > 12 ? [records[0], records.at(-1)] : records,
        digest: digestOf(records),
        // A failed read stops asking at no fixed moment.
        requests: result.error === null ? requests.toSorted() : null,
      },
    };
  }).pipe(
    Effect.provideService(HttpClient.HttpClient, client),
    Effect.provide(PlatformCrypto.layer),
  );
});

const target = NodePath.resolve(
  import.meta.dirname,
  "../../../rust/fixtures/golden/cursor_usage/node.json",
);
const recorded = await Effect.runPromise(Effect.forEach(cases, record));
NodeFS.mkdirSync(NodePath.dirname(target), { recursive: true });
NodeFS.writeFileSync(target, `${JSON.stringify({ start: START, cases: recorded }, null, 1)}\n`);
console.log(`${recorded.length} cases, with ${goldenHome} as the home`);

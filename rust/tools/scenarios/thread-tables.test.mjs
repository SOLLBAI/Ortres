import * as NodeAssert from "node:assert/strict";
import * as NodeCrypto from "node:crypto";
import * as NodeTest from "node:test";

import { entityOf, evenOut, evenSessionStops, histories, withDefaults } from "./thread-tables.mjs";

const id = () => NodeCrypto.randomUUID();
const event = (type, payload) => ({ type, payload });

/** What one run leaves: two provider threads, a run on each, and the events of the runs. */
function leftBy({ time, swap = false, change = (parts) => parts }) {
  const [first, second] = [id(), id()];
  const parts = change({
    rows: [
      { kind: "threads", value: { id: `provider:${first}`, title: "First", at: time } },
      { kind: "threads", value: { id: `provider:${second}`, title: "Second", at: time } },
      { kind: "runs", value: { ordinal: 1, on: `provider:${first}`, sequence: time.length } },
      { kind: "runs", value: { ordinal: 2, on: `provider:${second}`, sequence: 7 } },
    ],
    events: [
      event("run.updated", { id: "run-1", status: "running" }),
      event("message.updated", { id: "message", text: "Hel", streaming: true, updatedAt: time }),
      event("message.updated", { id: "message", text: "Hello", streaming: true, updatedAt: time }),
      event("message.updated", { id: "message", text: "Hello.", streaming: false }),
      event("run.updated", { id: "run-1", status: "completed" }),
    ],
  });
  if (swap) parts.rows.reverse();
  const events = parts.events.map(({ type, payload }) => ({
    entity: entityOf(type, payload, "thread"),
    type,
    payload,
  }));
  const told = histories(events).map((value) => ({ kind: "events", value }));
  return evenOut([...parts.rows, ...told], (text) => text);
}

const reference = () => leftBy({ time: "2026-01-01T00:00:00.000Z" });
const other = (change) => leftBy({ time: "2027-02-02T10:20:30Z", swap: true, change });
const differs = (change) => NodeAssert.notDeepEqual(other(change), reference());

NodeTest.test("two runs that did the same are equal", () => {
  NodeAssert.deepEqual(other(), reference());
});

NodeTest.test("a time in an id does not count, the rest of the id does", () => {
  const stopped = (run, time) => {
    const command = `server:force-stop:run:thread:${run}:ordinal:1:${time}`;
    const value = { command, event: `event:command:${encodeURIComponent(command)}:end` };
    return evenOut([{ kind: "receipts", value }], (text) => text);
  };
  NodeAssert.deepEqual(stopped("a", 1_767_225_600_000), stopped("a", 1_798_457_355_707));
  NodeAssert.notDeepEqual(stopped("a", 1_767_225_600_000), stopped("b", 1_767_225_600_000));
});

NodeTest.test(
  "the pieces of a streamed text and the order of independent events do not count",
  () => {
    const change = ({ rows, events: [running, first, , done, completed] }) => ({
      rows,
      events: [first, running, completed, done],
    });
    NodeAssert.deepEqual(other(change), reference());
  },
);

NodeTest.test(
  "which command of a stopping server ends a session does not count, what else it did does",
  () => {
    const left = (session, more = []) =>
      evenSessionStops([
        ...[["provider-session.updated", session], ...more].map(([type, of]) => {
          const command = `command:runtime-reconcile:shutdown:${of}:now`;
          const value = { type, command_id: command, correlation_id: command };
          return { kind: "orchestration_events", value };
        }),
        ...[...new Set(["a", ...more.map(([, of]) => of)])].map((of) => ({
          kind: "orchestration_command_receipts",
          value: { command_id: `command:runtime-reconcile:shutdown:${of}:now` },
        })),
      ]);
    const run = [["run.updated", "a"]];
    NodeAssert.deepEqual(left("a", run), left("sessions", run));
    NodeAssert.equal(left("a", run).length, 3);
    NodeAssert.equal(left("a").length, 1);
  },
);

NodeTest.test("a row that names the wrong record differs", () => {
  differs(({ rows: [a, b, run, last], events }) => ({
    rows: [a, b, run, { ...last, value: { ...last.value, on: run.value.on } }],
    events,
  }));
});

NodeTest.test("a row that is missing or stored twice differs", () => {
  differs(({ rows, events }) => ({ rows: rows.slice(1), events }));
  differs(({ rows, events }) => ({ rows: [...rows, rows[2]], events }));
});

NodeTest.test("events of one record in another order, or one of them lost, differ", () => {
  differs(({ rows, events }) => ({ rows, events: events.toReversed() }));
  differs(({ rows, events }) => ({ rows, events: events.slice(1) }));
});

NodeTest.test("an event that is stored twice differs, though only a time changed", () => {
  differs(({ rows, events }) => ({ rows, events: [...events, events.at(-1)] }));
});

NodeTest.test("the defaults of the contract count as stored, other values do not", () => {
  const type = "provider-thread.updated";
  const stored = {
    pendingBackgroundTasks: [],
    contextUsage: null,
    nativeMetadata: null,
    goal: null,
  };
  NodeAssert.deepEqual(withDefaults(type, { id: "a" }), { ...stored, id: "a" });
  NodeAssert.deepEqual(withDefaults(type, { goal: "b" }), { ...stored, goal: "b" });
  NodeAssert.deepEqual(withDefaults("run.updated", { id: "a" }), { id: "a" });
});

NodeTest.test("another final text differs", () => {
  differs(({ rows, events: [a, b, c, done, e] }) => ({
    rows,
    events: [a, b, c, event(done.type, { ...done.payload, text: "Hello" }), e],
  }));
});

NodeTest.test("the nodes of a projection may swap, but not differ", () => {
  const first = { id: "node:1b0b8a0e-0000-4000-8000-000000000001", kind: "subagent" };
  const second = { id: "node:1b0b8a0e-0000-4000-8000-000000000002", kind: "assistant_message" };
  const projection = (nodes) => evenOut([{ kind: "projection", value: { nodes } }], (text) => text);
  NodeAssert.deepEqual(projection([first, second]), projection([second, first]));
  NodeAssert.notDeepEqual(projection([first, second]), projection([first, first]));
});

NodeTest.test("only the idle state of a session that is opened again does not count", () => {
  const told = (...states) =>
    histories(
      states.map(([status, lastRunOrdinal]) => {
        const payload = { id: "thread", status, lastRunOrdinal };
        const type = "provider-thread.updated";
        return { entity: entityOf(type, payload, "thread"), type, payload };
      }),
    );
  const sent = [
    ["idle", 1],
    ["idle", 2],
  ];
  const ended = [
    ["active", 2],
    ["idle", 2],
  ];
  NodeAssert.deepEqual(told(...sent, ["idle", 2], ...ended), told(...sent, ...ended));
  NodeAssert.notDeepEqual(told(...sent, ...ended, ["idle", 2]), told(...sent, ...ended));
  NodeAssert.notDeepEqual(told(["idle", 1], ...ended), told(...sent, ...ended));
});

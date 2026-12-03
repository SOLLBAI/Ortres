import { describe, expect, it } from "vite-plus/test";

import { ListDeltaTracker } from "./listDelta.ts";

interface Row {
  readonly id: string;
  readonly value: string;
}

const tracker = () =>
  new ListDeltaTracker<Row, string>(
    (row) => row.id,
    (row) => row.id,
    (row) => row.value,
  );

describe("ListDeltaTracker", () => {
  it("answers a first read in full and names it version 1", () => {
    const deltas = tracker();
    const first = deltas.observe("list", [{ id: "a", value: "one" }], undefined);
    expect(first.version).toBe(1);
    expect(first.entries).toEqual([{ id: "a", value: "one" }]);
    expect(first.delta).toMatchObject({ version: 1, reset: true });
    expect(first.delta.added).toEqual([{ id: "a", value: "one" }]);
  });

  it("answers an unchanged poll with no rows", () => {
    const deltas = tracker();
    deltas.observe("list", [{ id: "a", value: "one" }], undefined);
    const same = deltas.observe("list", [{ id: "a", value: "one" }], 1);
    expect(same.notModified).toBe(true);
    expect(same.entries).toEqual([]);
    expect(same.delta).toMatchObject({ version: 1, reset: false, added: [], updated: [] });
  });

  it("sends only the rows that changed", () => {
    const deltas = tracker();
    deltas.observe(
      "list",
      [
        { id: "a", value: "one" },
        { id: "b", value: "two" },
      ],
      undefined,
    );
    const next = deltas.observe(
      "list",
      [
        { id: "a", value: "one" },
        { id: "b", value: "changed" },
        { id: "c", value: "three" },
      ],
      1,
    );
    expect(next.version).toBe(2);
    expect(next.entries).toEqual([]);
    expect(next.delta.added).toEqual([{ id: "c", value: "three" }]);
    expect(next.delta.updated).toEqual([{ id: "b", value: "changed" }]);
    expect(next.delta.removed).toEqual([]);
  });

  it("names removed rows and resets a caller that fell out of history", () => {
    const deltas = new ListDeltaTracker<Row, string>(
      (row) => row.id,
      (row) => row.id,
      (row) => row.value,
      1,
    );
    deltas.observe("list", [{ id: "a", value: "one" }], undefined);
    deltas.observe("list", [{ id: "b", value: "two" }], 1);
    const stale = deltas.observe("list", [{ id: "b", value: "two" }], 1);
    expect(stale.delta.reset).toBe(true);
    expect(stale.entries).toEqual([{ id: "b", value: "two" }]);
    const current = deltas.observe("list", [{ id: "b", value: "two" }], 2);
    expect(current.notModified).toBe(true);
  });
});

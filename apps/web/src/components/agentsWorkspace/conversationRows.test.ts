import { describe, expect, it } from "vite-plus/test";

import { partitionPinnedRows } from "./conversationRows";

describe("partitionPinnedRows", () => {
  it("moves pinned rows above the rest and keeps each order", () => {
    const rows = [
      { id: "a", favorite: false },
      { id: "team", favorite: true },
      { id: "b", favorite: false },
      { id: "pinned-agent", favorite: true },
    ];

    const { pinned, rest } = partitionPinnedRows(rows);

    expect(pinned.map((row) => row.id)).toEqual(["team", "pinned-agent"]);
    expect(rest.map((row) => row.id)).toEqual(["a", "b"]);
  });

  it("leaves an unpinned list untouched", () => {
    const rows = [
      { id: "a", favorite: false },
      { id: "b", favorite: false },
    ];

    expect(partitionPinnedRows(rows)).toEqual({ pinned: [], rest: rows });
  });
});

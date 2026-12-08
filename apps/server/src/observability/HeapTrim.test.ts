import { assert, describe, it } from "@effect/vitest";

import * as HeapTrim from "./HeapTrim.ts";

const mb = (value: number) => value * 1024 * 1024;

describe("HeapTrim.shouldTrim", () => {
  it("leaves small heaps alone", () => {
    assert.isFalse(HeapTrim.shouldTrim(mb(400), 0));
  });

  it("trims a large heap that doubled what survived the last trim", () => {
    assert.isTrue(HeapTrim.shouldTrim(mb(600), 0));
    assert.isTrue(HeapTrim.shouldTrim(mb(1000), mb(500)));
    assert.isFalse(HeapTrim.shouldTrim(mb(900), mb(500)));
  });
});

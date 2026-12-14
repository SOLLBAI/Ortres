import { assert, describe, it } from "@effect/vitest";

import * as HeapTrim from "./HeapTrim.ts";

const mb = (value: number) => value * 1024 * 1024;

describe("HeapTrim.shouldTrim", () => {
  it("leaves small heaps alone", () => {
    assert.isFalse(HeapTrim.shouldTrim(mb(200), 0));
  });

  it("trims a heap holding 128 MB more than survived the last trim", () => {
    assert.isTrue(HeapTrim.shouldTrim(mb(300), 0));
    assert.isFalse(HeapTrim.shouldTrim(mb(350), mb(250)));
  });

  // Measured: 405 MB of heap held 215 MB of live data after a 100-thread burst ended.
  it("trims after a burst whose mid-burst survivors were large", () => {
    assert.isTrue(HeapTrim.shouldTrim(mb(405), mb(250)));
  });
});

const assert = require("node:assert/strict");
const { test } = require("node:test");

const { buildStats } = require("./marketplace-stats.cjs");

const items = [
  { id: "mcp:own", repository: "a/own", addedAt: "2027-01-01" },
  { id: "mcp:one", repository: "a/shared", addedAt: "2026-11-30" },
  { id: "mcp:two", repository: "a/shared", addedAt: "2026-11-30" },
  { id: "skill:none", repository: null, addedAt: "2026-11-30" },
];

test("counts the stars of a week, and none for a shared or missing repository", () => {
  const history = { "a/own": { "2026-12-25": 90, "2026-12-24": 80, "2026-12-01": 1 } };
  const built = buildStats(items, { "a/own": 100, "a/shared": 5000 }, history, "2027-01-01");
  assert.deepEqual(built.stats.items, {
    "mcp:own": { stars: 100, newStars: 10, addedAt: "2027-01-01" },
    "mcp:one": { stars: null, newStars: null, addedAt: "2026-11-30" },
    "mcp:two": { stars: null, newStars: null, addedAt: "2026-11-30" },
    "skill:none": { stars: null, newStars: null, addedAt: "2026-11-30" },
  });
  assert.deepEqual(built.history, {
    "a/own": { "2026-12-25": 90, "2026-12-24": 80, "2027-01-01": 100 },
  });
});

test("claims no growth before a week of counts, and never a negative one", () => {
  const first = buildStats(items, { "a/own": 100 }, {}, "2027-01-01");
  assert.equal(first.stats.items["mcp:own"].newStars, null);
  const history = { "a/own": { "2026-12-25": 120 } };
  const fewer = buildStats(items, { "a/own": 100 }, history, "2027-01-01");
  assert.equal(fewer.stats.items["mcp:own"].newStars, 0);
});

test("keeps the history of a repository that did not answer", () => {
  const history = { "a/own": { "2026-12-31": 99 } };
  const built = buildStats(items, {}, history, "2027-01-01");
  assert.equal(built.stats.items["mcp:own"].stars, null);
  assert.deepEqual(built.history, history);
});

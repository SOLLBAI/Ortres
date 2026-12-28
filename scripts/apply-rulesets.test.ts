import { describe, expect, it } from "vite-plus/test";
import {
  canonical,
  describeChange,
  diffRulesets,
  parseRemoteList,
  type Ruleset,
} from "./apply-rulesets.ts";

const mainLocal: Ruleset = {
  name: "main",
  target: "branch",
  enforcement: "active",
  conditions: { ref_name: { include: ["refs/heads/main"], exclude: [] } },
  bypass_actors: [{ actor_id: 5, actor_type: "RepositoryRole", bypass_mode: "pull_request" }],
  rules: [{ type: "non_fast_forward" }, { type: "deletion" }],
};

// Sample answer shaped like GET repos/{owner}/{repo}/rulesets/{id}: extra keys, other key order.
const mainRemote = {
  id: 11,
  node_id: "RRS_example",
  source: "SOLLBAI/Ortres",
  name: "main",
  enforcement: "active",
  target: "branch",
  bypass_actors: [{ bypass_mode: "pull_request", actor_type: "RepositoryRole", actor_id: 5 }],
  conditions: { ref_name: { exclude: [], include: ["refs/heads/main"] } },
  rules: [{ type: "non_fast_forward" }, { type: "deletion" }],
};

describe("canonical", () => {
  it("ignores key order but not values", () => {
    expect(canonical({ a: 1, b: [{ d: 2, c: 3 }] })).toBe(canonical({ b: [{ c: 3, d: 2 }], a: 1 }));
    expect(canonical({ a: 1 })).not.toBe(canonical({ a: 2 }));
    expect(canonical([1, 2])).not.toBe(canonical([2, 1]));
  });
});

describe("diffRulesets", () => {
  it("reports no change when GitHub holds the same ruleset", () => {
    const changes = diffRulesets([mainLocal], [mainRemote]);
    expect(changes).toEqual([{ kind: "same", name: "main" }]);
  });

  it("names the fields that differ and keeps the remote id for an update", () => {
    const remote = { ...mainRemote, enforcement: "evaluate", rules: [{ type: "deletion" }] };
    const [change] = diffRulesets([mainLocal], [remote]);
    expect(change).toMatchObject({
      kind: "update",
      name: "main",
      id: 11,
      fields: ["enforcement", "rules"],
    });
    expect(describeChange(change!)).toBe("update    main (differs in: enforcement, rules)");
  });

  it("plans a create for a file with no ruleset on GitHub", () => {
    const [change] = diffRulesets([mainLocal], []);
    expect(change).toEqual({ kind: "create", name: "main", local: mainLocal });
  });

  it("lists a ruleset that exists only on GitHub without planning to delete it", () => {
    const changes = diffRulesets([], [{ ...mainRemote, name: "old" }]);
    expect(changes).toEqual([{ kind: "remote-only", name: "old", id: 11 }]);
    expect(describeChange(changes[0]!)).toContain("left alone");
  });
});

describe("parseRemoteList", () => {
  it("fetches each ruleset by id, since the list answer has no rules", () => {
    const asked: number[] = [];
    const remote = parseRemoteList('[{"id": 11, "name": "main"}]', (id) => {
      asked.push(id);
      return JSON.stringify(mainRemote);
    });
    expect(asked).toEqual([11]);
    expect(remote[0]).toMatchObject({ id: 11, name: "main" });
  });
});

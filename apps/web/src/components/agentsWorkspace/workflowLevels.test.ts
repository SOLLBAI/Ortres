import { describe, expect, it } from "vite-plus/test";

import type { EdgeKind, WorkspaceEdge } from "./types";
import { createAgent } from "./workspaceData";
import { workflowLevels } from "./workflowLevels";

const lead = createAgent({ name: "Lead" });
const dev = createAgent({ name: "Dev" });
const scout = createAgent({ name: "Scout" });
const reviewer = createAgent({ name: "Reviewer" });
const members = [reviewer, scout, dev, lead];

const edge = (source: string, target: string, kind: EdgeKind = "delegation"): WorkspaceEdge => ({
  id: `${source}-${target}`,
  source,
  target,
  kind,
  condition: "always",
});
const names = (edges: ReadonlyArray<WorkspaceEdge>) =>
  workflowLevels(members, edges).map((row) => row.map((member) => member.name));

describe("workflowLevels", () => {
  it("puts each member one step after who hands it work", () => {
    expect(
      names([
        edge(lead.id, dev.id),
        edge(lead.id, scout.id),
        edge(dev.id, reviewer.id, "dependency"),
      ]),
    ).toEqual([["Lead"], ["Scout", "Dev"], ["Reviewer"]]);
  });

  it("shows a review loop once, also when nobody outside it starts it", () => {
    expect(names([edge(dev.id, reviewer.id), edge(reviewer.id, dev.id)])).toEqual([
      ["Reviewer"],
      ["Dev"],
    ]);
  });

  it("leaves out members that only talk or report", () => {
    expect(names([edge(lead.id, dev.id), edge(dev.id, scout.id, "communication")])).toEqual([
      ["Lead"],
      ["Dev"],
    ]);
  });
});

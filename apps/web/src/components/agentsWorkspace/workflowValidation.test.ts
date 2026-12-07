import { describe, expect, it } from "vite-plus/test";

import type { WorkspaceEdge } from "./types";
import { parseMermaidWorkflow } from "./workflowMermaid";
import { validateWorkflow } from "./workflowValidation";
import { createAgent } from "./workspaceData";

const agent = (id: string, parentId: string | null = null) => ({
  ...createAgent({ name: id, harness: "Codex", providerInstanceId: "codex" }),
  id,
  parentId,
});

const edge = (
  source: string,
  target: string,
  extra: Partial<WorkspaceEdge> = {},
): WorkspaceEdge => ({
  id: `${source}-${target}`,
  source,
  target,
  kind: "delegation",
  condition: "always",
  ...extra,
});

const codes = (issues: ReturnType<typeof validateWorkflow>) => issues.map((issue) => issue.code);

describe("validateWorkflow", () => {
  it("accepts a simple team", () => {
    const agents = [agent("d"), agent("b", "d"), agent("q", "d")];
    expect(validateWorkflow(agents, [edge("d", "b"), edge("d", "q")], "d")).toEqual([]);
  });

  it("flags a rework loop only when nothing caps it", () => {
    const agents = [agent("d"), agent("dev", "d"), agent("qa", "d")];
    const loop = [edge("d", "dev"), edge("dev", "qa", { kind: "dependency" }), edge("qa", "dev")];
    expect(codes(validateWorkflow(agents, loop, "d"))).toEqual(["unbounded-loop"]);
    const capped = [...loop.slice(0, 2), edge("qa", "dev", { maxLoops: 3 })];
    expect(validateWorkflow(agents, capped, "d")).toEqual([]);
  });

  it("does not treat a reports-to result edge as a loop", () => {
    const agents = [agent("m"), agent("w", "m")];
    const edges = [edge("m", "w"), edge("w", "m", { kind: "result" })];
    expect(validateWorkflow(agents, edges, "m")).toEqual([]);
  });

  it("requires every cycle to be capped, not just any cycle in the group", () => {
    const agents = [agent("a"), agent("b", "a"), agent("c", "b")];
    const edges = [edge("a", "b", { maxLoops: 3 }), edge("b", "a"), edge("b", "c"), edge("c", "b")];
    const issues = validateWorkflow(agents, edges, "a");
    expect(codes(issues)).toEqual(["unbounded-loop"]);
    expect([...(issues[0]?.agentIds ?? [])].sort()).toEqual(["b", "c"]);
  });

  it("flags very deep chains and overloaded managers", () => {
    const chain = ["d", "1", "2", "3"].map((id, index, all) =>
      agent(id, index === 0 ? null : all[index - 1]!),
    );
    const deep = validateWorkflow(chain, [], "d", { maxDepth: 2, maxReports: 7 });
    expect(deep[0]).toMatchObject({ code: "too-deep", agentIds: ["3"], detail: { depth: 3 } });

    const wide = [agent("m"), ...["a", "b", "c"].map((id) => agent(id, "m"))];
    expect(codes(validateWorkflow(wide, [], "m", { maxDepth: 5, maxReports: 2 }))).toEqual([
      "too-many-reports",
    ]);
  });

  it("flags agents that are not connected to the team", () => {
    const agents = [agent("d"), agent("lost"), agent("x"), agent("y")];
    const issues = validateWorkflow(agents, [edge("x", "y")], "d");
    expect(issues.find((issue) => issue.code === "isolated")?.agentIds).toEqual(["lost"]);
    expect(issues.find((issue) => issue.code === "unreachable")?.agentIds).toEqual(["x", "y"]);
  });
});

describe("mermaid loop caps", () => {
  it("reads max N from a link label", () => {
    const parsed = parseMermaidWorkflow("flowchart LR\n QA -->|failure max 3| Dev");
    expect(parsed.links[0]).toMatchObject({ condition: "failure", maxLoops: 3 });
  });
});

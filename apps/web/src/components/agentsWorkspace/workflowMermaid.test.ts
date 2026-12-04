import { describe, expect, it } from "vite-plus/test";

import {
  applyMermaidWorkflow,
  extractMermaidBlock,
  parseMermaidWorkflow,
  planMermaidWorkflow,
  workflowToMermaid,
} from "./workflowMermaid";
import { createAgent } from "./workspaceData";

describe("parseMermaidWorkflow", () => {
  it("reads nodes, arrow kinds, conditions and chains", () => {
    const parsed = parseMermaidWorkflow(`flowchart TD
      D[Deputy] --> B[Backend]
      B -->|success| Q(QA)
      B -.-> F{Frontend}
      Q ==> D
      B -- failure --> D
      F --- Q; D --> B --> Q`);
    expect(parsed.errors).toEqual([]);
    expect(parsed.nodes.map((node) => node.label)).toEqual(["Deputy", "Backend", "QA", "Frontend"]);
    expect(parsed.links).toEqual([
      { from: "D", to: "B", kind: "delegation", condition: "always" },
      { from: "B", to: "Q", kind: "delegation", condition: "success" },
      { from: "B", to: "F", kind: "dependency", condition: "always" },
      { from: "Q", to: "D", kind: "result", condition: "always" },
      { from: "B", to: "D", kind: "delegation", condition: "failure" },
      { from: "F", to: "Q", kind: "communication", condition: "always" },
      { from: "D", to: "B", kind: "delegation", condition: "always" },
      { from: "B", to: "Q", kind: "delegation", condition: "always" },
    ]);
  });

  it("reports lines it cannot read", () => {
    expect(parseMermaidWorkflow("graph LR\n  ??? --> A").errors).toEqual(["??? --> A"]);
  });
});

describe("workflow round trip", () => {
  it("exports agents and links, and matches them back by name", () => {
    const deputy = createAgent({ name: "Deputy" });
    const backend = createAgent({ name: "Backend Agent" });
    const code = workflowToMermaid(
      [deputy, backend],
      [
        {
          id: "e",
          source: deputy.id,
          target: backend.id,
          kind: "dependency",
          condition: "success",
        },
      ],
    );
    expect(code).toContain('Backend_Agent["Backend Agent"]');
    expect(code).toContain("Deputy -.->|success| Backend_Agent");
    const plan = planMermaidWorkflow(`${code}\n  Backend_Agent --> Reviewer`, [deputy, backend]);
    expect(plan.matched.get("Deputy")).toBe(deputy.id);
    expect(plan.matched.get("Backend_Agent")).toBe(backend.id);
    expect(plan.newNodes.map((node) => node.label)).toEqual(["Reviewer"]);
  });
});

describe("extractMermaidBlock", () => {
  it("finds a fenced mermaid block in a chat message", () => {
    expect(extractMermaidBlock("Plan:\n```mermaid\nflowchart LR\nA --> B\n```\nDone")).toBe(
      "flowchart LR\nA --> B",
    );
    expect(extractMermaidBlock("no diagram")).toBeNull();
  });
});

describe("applyMermaidWorkflow", () => {
  it("adds unknown nodes to the team, replaces team links and keeps other agents", () => {
    const deputy = { ...createAgent({ name: "Deputy" }), groupId: "g" };
    const backend = { ...createAgent({ name: "Backend" }), groupId: "g" };
    const outsider = createAgent({ name: "Solo" });
    const state = {
      version: 1 as const,
      projectId: "p",
      agents: [deputy, backend, outsider],
      edges: [
        {
          id: "old",
          source: backend.id,
          target: deputy.id,
          kind: "delegation" as const,
          condition: "always" as const,
        },
      ],
      groups: [],
      tasks: [],
      messages: {},
      events: [],
      viewport: { x: 0, y: 0, zoom: 1 },
      updatedAt: "",
    };
    const next = applyMermaidWorkflow(state, {
      groupId: "g",
      parentId: deputy.id,
      code: "flowchart LR\n Deputy --> Backend --> QA",
      harness: { id: "codex", label: "Codex", model: "gpt" },
    });
    const qa = next.agents.find((agent) => agent.name === "QA")!;
    expect(qa.groupId).toBe("g");
    expect(qa.role).toBe("Member");
    expect(next.edges.map((edge) => [edge.source, edge.target])).toEqual([
      [deputy.id, backend.id],
      [backend.id, qa.id],
    ]);
    expect(next.agents.find((agent) => agent.id === outsider.id)).toEqual(outsider);
    // Laid out left to right by flow order.
    expect(qa.x).toBeGreaterThan(next.agents.find((agent) => agent.id === backend.id)!.x);
  });
});

describe("mermaid hierarchy", () => {
  it("takes authority from delegation arrows, whatever the labels say", () => {
    const deputy = { ...createAgent({ name: "Deputy" }), groupId: "g" };
    const state = {
      version: 1 as const,
      projectId: "p",
      agents: [deputy],
      edges: [],
      groups: [],
      tasks: [],
      messages: {},
      events: [],
      viewport: { x: 0, y: 0, zoom: 1 },
      updatedAt: "",
    };
    const next = applyMermaidWorkflow(state, {
      groupId: "g",
      parentId: deputy.id,
      code: ["flowchart TD", "QL[Quản lý] --> CN[Công nhân]", "CN -.-> QL", "Deputy --> QL"].join(
        "\n",
      ),
      harness: null,
    });
    const manager = next.agents.find((agent) => agent.name === "Quản lý")!;
    const worker = next.agents.find((agent) => agent.name === "Công nhân")!;
    expect(worker.parentId).toBe(manager.id);
    expect(manager.parentId).toBe(deputy.id);
    // A dependency arrow back up does not make the worker the manager's boss.
    expect(next.agents.find((agent) => agent.id === deputy.id)!.parentId).toBe(deputy.parentId);
  });
});

describe("mermaid prompts", () => {
  it("reads, applies and exports per-agent system prompts", () => {
    const deputy = { ...createAgent({ name: "Deputy" }), groupId: "g" };
    const state = {
      version: 1 as const,
      projectId: "p",
      agents: [deputy],
      edges: [],
      groups: [],
      tasks: [],
      messages: {},
      events: [],
      viewport: { x: 0, y: 0, zoom: 1 },
      updatedAt: "",
    };
    const code = [
      "flowchart LR",
      "Deputy --> Backend",
      "%% prompt Backend: Own the API layer.",
      "%% prompt Backend: Write integration tests.",
      "%% prompt Deputy: Coordinate and report to the user.",
    ].join("\n");
    expect(parseMermaidWorkflow(code).prompts.get("Backend")).toBe(
      "Own the API layer.\nWrite integration tests.",
    );
    const next = applyMermaidWorkflow(state, {
      groupId: "g",
      parentId: deputy.id,
      code,
      harness: null,
    });
    const backend = next.agents.find((agent) => agent.name === "Backend")!;
    expect(backend.instructions).toBe("Own the API layer.\nWrite integration tests.");
    expect(next.agents.find((agent) => agent.id === deputy.id)!.instructions).toBe(
      "Coordinate and report to the user.",
    );
    const exported = workflowToMermaid(next.agents, next.edges);
    expect(exported).toContain("%% prompt Backend: Own the API layer.");
    expect(exported).toContain("%% prompt Backend: Write integration tests.");
  });
});

describe("a workflow drawn by an agent from the team chat", () => {
  it("maps nodes labelled with member names onto the existing members", () => {
    const one = createAgent({ name: "1" });
    const two = createAgent({ name: "2" });
    const three = createAgent({ name: "3" });
    const plan = planMermaidWorkflow(
      [
        "flowchart LR",
        '  n1["1"] --> n2["2"]',
        '  n2 --> n3["3"]',
        "  n3 ==> n2",
        "  n2 -->|failure| n3",
        "  n2 ==> n1",
        "  %% prompt n3: Implement only what the spec says.",
      ].join("\n"),
      [one, two, three],
    );
    expect(plan.newNodes).toEqual([]);
    expect(plan.errors).toEqual([]);
    expect(new Set(plan.matched.values())).toEqual(new Set([one.id, two.id, three.id]));
    expect(plan.links).toHaveLength(5);
  });
});

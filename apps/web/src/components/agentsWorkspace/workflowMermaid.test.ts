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

  it("keeps quoted labels that contain parentheses or brackets", () => {
    const parsed = parseMermaidWorkflow(
      [
        "flowchart LR",
        '  m["Manager"] -->|delegates| w["Worker (backend)"]',
        '  l["Lead [PM]"] --> m',
      ].join("\n"),
    );
    expect(parsed.errors).toEqual([]);
    expect(parsed.nodes.map((node) => node.label)).toEqual([
      "Manager",
      "Worker (backend)",
      "Lead [PM]",
    ]);
    expect(parsed.links).toHaveLength(2);
  });
});

describe("prompt lines", () => {
  it("keeps a semicolon inside a prompt as prose, not a new statement", () => {
    const parsed = parseMermaidWorkflow(
      [
        "flowchart LR",
        "  a[A] -->|delegates| b[B]",
        "  %% prompt b: Handle loading, empty and error states; check keyboard access.",
      ].join(String.fromCharCode(10)),
    );
    expect(parsed.errors).toEqual([]);
    expect(parsed.links).toHaveLength(1);
    expect(parsed.prompts.get("b")).toBe(
      "Handle loading, empty and error states; check keyboard access.",
    );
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
    // Readable ids, and what the link means written on its label.
    expect(code).toContain('backend_agent["Backend Agent"]');
    expect(code).toContain("deputy -->|then on success| backend_agent");
    const plan = planMermaidWorkflow(`${code}\n  backend_agent --> Reviewer`, [deputy, backend]);
    expect(plan.matched.get("deputy")).toBe(deputy.id);
    expect(plan.matched.get("backend_agent")).toBe(backend.id);
    expect(plan.newNodes.map((node) => node.label)).toEqual(["Reviewer"]);
    expect(plan.links[0]).toMatchObject({ kind: "dependency", condition: "success" });
  });

  it("matches members with the same name by their exported ids", () => {
    const first = createAgent({ name: "Kilo Code" });
    const second = createAgent({ name: "Kilo Code" });
    const code = workflowToMermaid(
      [first, second],
      [
        {
          id: "e",
          source: first.id,
          target: second.id,
          kind: "delegation",
          condition: "always",
        },
      ],
    );
    const plan = planMermaidWorkflow(code, [first, second]);
    expect(plan.newNodes).toEqual([]);
    expect(plan.matched.size).toBe(2);
    expect(new Set(plan.matched.values())).toEqual(new Set([first.id, second.id]));
  });

  it("reads what each link means from its label, and the older arrow styles too", () => {
    const links = (source: string) =>
      parseMermaidWorkflow(source).links.map(({ kind, condition, maxLoops }) => ({
        kind,
        condition,
        ...(maxLoops === undefined ? {} : { maxLoops }),
      }));
    expect(
      links(
        [
          "flowchart LR",
          "  pm -->|delegates| dev",
          "  dev -->|reports to| pm",
          "  dev -->|then| qa",
          "  qa <-->|talks| dev",
          "  qa -->|delegates on failure, max 3| dev",
          "  pm --> dev",
        ].join("\n"),
      ),
    ).toEqual([
      { kind: "delegation", condition: "always" },
      { kind: "result", condition: "always" },
      { kind: "dependency", condition: "always" },
      { kind: "communication", condition: "always" },
      { kind: "delegation", condition: "failure", maxLoops: 3 },
      { kind: "delegation", condition: "always" },
    ]);
    expect(links("flowchart LR\n  a -.-> b\n  b ==> a\n  a --- b\n  a -->|failure| b")).toEqual([
      { kind: "dependency", condition: "always" },
      { kind: "result", condition: "always" },
      { kind: "communication", condition: "always" },
      { kind: "delegation", condition: "failure" },
    ]);
  });

  it("gives nodes readable ids, whatever the name's script", () => {
    const code = workflowToMermaid(
      [createAgent({ name: "Quản lý" }), createAgent({ name: "1" }), createAgent({ name: "1" })],
      [],
    );
    expect(code).toContain('quan_ly["Quản lý"]');
    expect(code).toContain('member_1["1"]');
    expect(code).toContain('member_1_2["1"]');
  });
});

describe("extractMermaidBlock", () => {
  it("finds a fenced mermaid block in a chat message", () => {
    expect(extractMermaidBlock("Plan:\n```mermaid\nflowchart LR\nA --> B\n```\nDone")).toBe(
      "flowchart LR\nA --> B",
    );
    expect(extractMermaidBlock("no diagram")).toBeNull();
  });

  it("takes the diagram a reply ends with, not a draft sketched before it", () => {
    const draft = '```mermaid\nflowchart LR\n  a["A"]\n  ...\n  %% prompt a: ...\n```';
    const real = '```mermaid\nflowchart LR\n  a["A"] --> b["B"]\n  %% prompt b: Fix it.\n```';
    expect(extractMermaidBlock(`Thinking:\n${draft}\nNow the real one:\n${real}\nDone`)).toBe(
      'flowchart LR\n  a["A"] --> b["B"]\n  %% prompt b: Fix it.',
    );
    // With no clean block, the first one still comes back so its errors can show.
    expect(extractMermaidBlock(draft)).toContain("...");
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

  it("leaves the team alone when the diagram has unreadable lines", () => {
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
      code: "flowchart LR\n ??? --> Deputy",
      harness: null,
    });
    expect(next).toBe(state);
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
    expect(exported).toContain("%% prompt backend: Own the API layer.");
    expect(exported).toContain("%% prompt backend: Write integration tests.");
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

import type { ServerProvider } from "@t3tools/contracts";
import { describe, expect, it } from "vite-plus/test";

import { agentEffortSelection, reasoningEffortDescriptor } from "./agentEffort";
import type { WorkspaceAgent } from "./types";

const provider = {
  instanceId: "p1",
  driver: "codex",
  enabled: true,
  installed: true,
  status: "ready",
  models: [
    {
      slug: "gpt-5",
      name: "GPT-5",
      isCustom: false,
      capabilities: {
        optionDescriptors: [
          {
            id: "reasoningEffort",
            label: "Reasoning effort",
            type: "select",
            options: [
              { id: "low", label: "Low" },
              { id: "high", label: "High", isDefault: true },
            ],
            currentValue: "high",
          },
        ],
      },
    },
    { slug: "plain", name: "Plain", isCustom: false, capabilities: null },
  ],
} as unknown as ServerProvider;

const agent = {
  providerInstanceId: "p1",
  model: "gpt-5",
  effort: "low",
} as Pick<WorkspaceAgent, "providerInstanceId" | "model" | "effort">;

describe("agent effort", () => {
  it("finds the model's reasoning control", () => {
    expect(reasoningEffortDescriptor([provider], "p1", "gpt-5")?.id).toBe("reasoningEffort");
    expect(reasoningEffortDescriptor([provider], "p1", "plain")).toBeNull();
    expect(reasoningEffortDescriptor([provider], "missing", "gpt-5")).toBeNull();
  });

  it("turns a saved effort into the model selection option", () => {
    expect(agentEffortSelection([provider], agent)).toEqual([
      { id: "reasoningEffort", value: "low" },
    ]);
    expect(agentEffortSelection([provider], { ...agent, effort: "" })).toBeUndefined();
    expect(agentEffortSelection([provider], { ...agent, effort: "unknown" })).toBeUndefined();
    expect(agentEffortSelection([provider], { ...agent, model: "plain" })).toBeUndefined();
  });
});

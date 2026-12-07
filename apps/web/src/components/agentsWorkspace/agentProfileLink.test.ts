import type { AgentProfile } from "@t3tools/contracts";
import { describe, expect, it } from "vite-plus/test";

import {
  linkedAgentProfile,
  linkedProfileUpdateFields,
  workspaceAgentProfileFields,
} from "./agentProfileLink";
import { createAgent } from "./workspaceData";

describe("workspace agent profiles", () => {
  it("carries the agent's name, role and instructions into profile fields", () => {
    const agent = {
      ...createAgent({ name: "  Reviewer  " }),
      role: "Code reviewer",
      instructions: "Only flag real bugs.",
      providerInstanceId: "codex",
      model: "gpt-5.5",
    };
    expect(workspaceAgentProfileFields(agent)).toEqual({
      name: "Reviewer",
      description: "Code reviewer",
      instructions: "Only flag real bugs.",
      modelSelection: { instanceId: "codex", model: "gpt-5.5" },
    });
  });

  it("leaves the model out when the agent has no usable provider", () => {
    const agent = {
      ...createAgent({ name: "Reviewer" }),
      name: "  ",
      providerInstanceId: "",
      model: "gpt-5.5",
    };
    const fields = workspaceAgentProfileFields(agent);
    expect(fields.name).toBe("Agent");
    expect(fields.modelSelection).toBeUndefined();
  });

  it("finds the linked profile only while it still exists", () => {
    const agent = { ...createAgent({ name: "Reviewer" }), profileId: "reviewer" };
    const profile = { id: "reviewer" } as AgentProfile;
    expect(linkedAgentProfile(agent, [profile])).toBe(profile);
    expect(linkedAgentProfile(agent, [])).toBeUndefined();
  });

  it("keeps the fields only Settings edits when updating a linked profile", () => {
    const agent = {
      ...createAgent({ name: " Reviewer ", instructions: "Only flag real bugs." }),
      role: "Code reviewer",
      providerInstanceId: "codex",
      model: "gpt-5.5",
    };
    const linked = {
      id: "reviewer",
      icon: "🔎",
      accentColor: "#123456",
      runtimeMode: "auto",
      interactionMode: "plan",
      modelSelection: { instanceId: "codex", model: "old-model" },
    } as AgentProfile;

    expect(linkedProfileUpdateFields(agent, linked)).toEqual({
      name: "Reviewer",
      description: "Code reviewer",
      instructions: "Only flag real bugs.",
      modelSelection: { instanceId: "codex", model: "gpt-5.5" },
      icon: "🔎",
      accentColor: "#123456",
      runtimeMode: "auto",
      interactionMode: "plan",
    });
  });

  it("keeps the stored model when the agent has no usable provider", () => {
    const agent = {
      ...createAgent({ name: "Reviewer" }),
      providerInstanceId: "",
      model: "",
    };
    const linked = {
      id: "reviewer",
      modelSelection: { instanceId: "codex", model: "old-model" },
    } as AgentProfile;

    expect(linkedProfileUpdateFields(agent, linked).modelSelection).toEqual({
      instanceId: "codex",
      model: "old-model",
    });
  });
});

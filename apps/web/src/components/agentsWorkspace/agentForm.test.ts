import { describe, expect, it } from "vite-plus/test";

import {
  adoptDefaultProvider,
  agentDraftFromAgent,
  agentDraftIssues,
  agentPatchFromDraft,
  buildAgentFromDraft,
  initialAgentDraft,
  type ProviderOption,
} from "./agentForm";

const provider: ProviderOption = {
  id: "codex",
  label: "Codex",
  models: [
    { slug: "gpt-5", name: "GPT-5", isCustom: false },
    { slug: "gpt-5-mini", name: "GPT-5 mini", isCustom: false },
  ],
};

describe("agent draft validation", () => {
  it("requires a name", () => {
    expect(agentDraftIssues(initialAgentDraft(provider), [provider])).toEqual(["name"]);
    expect(agentDraftIssues(initialAgentDraft(provider, { name: "   " }), [provider])).toEqual([
      "name",
    ]);
  });

  it("requires a live provider and a model", () => {
    expect(agentDraftIssues(initialAgentDraft(undefined), [])).toEqual([
      "name",
      "provider",
      "model",
    ]);
    expect(
      agentDraftIssues(
        initialAgentDraft(provider, { name: "Reviewer", providerInstanceId: "gone" }),
        [provider],
      ),
    ).toEqual(["provider", "model"]);
    expect(
      agentDraftIssues(initialAgentDraft(provider, { name: "Reviewer", model: "" }), [provider]),
    ).toEqual(["model"]);
    expect(
      agentDraftIssues(initialAgentDraft(provider, { name: "Reviewer", model: "unknown" }), [
        provider,
      ]),
    ).toEqual(["model"]);
  });

  it("accepts a full draft", () => {
    expect(agentDraftIssues(initialAgentDraft(provider, { name: "Reviewer" }), [provider])).toEqual(
      [],
    );
  });
});

describe("adopting a provider that loads after the form mounts", () => {
  it("uses the first provider and its first model when the draft has none", () => {
    const draft = initialAgentDraft(undefined, { name: "Reviewer" });
    const adopted = adoptDefaultProvider(draft, [provider]);
    expect(adopted.providerInstanceId).toBe("codex");
    expect(adopted.providerLabel).toBe("Codex");
    expect(adopted.model).toBe("gpt-5");
  });

  it("keeps a chosen provider and does nothing without options", () => {
    const chosen = initialAgentDraft(provider, { name: "Reviewer" });
    expect(adoptDefaultProvider(chosen, [provider])).toBe(chosen);
    const waiting = initialAgentDraft(undefined, { name: "Reviewer" });
    expect(adoptDefaultProvider(waiting, [])).toBe(waiting);
  });
});

describe("building an agent from the draft", () => {
  it("keeps the trimmed fields, provider, model, and parent", () => {
    const agent = buildAgentFromDraft(
      initialAgentDraft(provider, {
        name: "  Reviewer  ",
        role: "  QA  ",
        parentId: "parent-1",
      }),
    );
    expect(agent.name).toBe("Reviewer");
    expect(agent.role).toBe("QA");
    expect(agent.providerInstanceId).toBe("codex");
    expect(agent.providerLabel).toBe("Codex");
    expect(agent.model).toBe("gpt-5");
    expect(agent.parentId).toBe("parent-1");
  });

  it("round-trips an existing agent through the edit draft and patch", () => {
    const agent = buildAgentFromDraft(
      initialAgentDraft(provider, {
        name: "Reviewer",
        role: "QA",
        instructions: "Review every change.",
        parentId: "parent-1",
      }),
    );
    const draft = agentDraftFromAgent(agent);
    expect(draft.name).toBe(agent.name);
    expect(draft.role).toBe(agent.role);
    expect(draft.instructions).toBe(agent.instructions);
    expect(draft.providerInstanceId).toBe(agent.providerInstanceId);
    expect(draft.model).toBe(agent.model);
    expect(draft.parentId).toBe(agent.parentId);

    const patch = agentPatchFromDraft(draft);
    expect(patch).toMatchObject({
      name: agent.name,
      role: agent.role,
      instructions: agent.instructions,
      providerInstanceId: agent.providerInstanceId,
      model: agent.model,
      parentId: agent.parentId,
    });
  });
});

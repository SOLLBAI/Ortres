import { describe, expect, it } from "vite-plus/test";

import {
  adoptDefaultProvider,
  agentDraftIssues,
  buildAgentFromDraft,
  initialAgentDraft,
  type ProviderOption,
} from "./agentForm";

const provider: ProviderOption = {
  id: "codex",
  label: "Codex",
  models: ["gpt-5", "gpt-5-mini"],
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
});

import { describe, expect, it } from "vite-plus/test";

import {
  adoptDefaultProvider,
  agentDraftFromAgent,
  agentDraftIssues,
  agentDraftIssueStep,
  agentPatchFromDraft,
  buildAgentFromDraft,
  initialAgentDraft,
  modelAfterProviderSwitch,
  providerSwitchPatch,
  type ProviderOption,
  isModelMissing,
} from "./agentForm";

const provider: ProviderOption = {
  id: "codex",
  label: "Codex",
  models: [
    { slug: "gpt-5", name: "GPT-5", isCustom: false },
    { slug: "gpt-5-mini", name: "GPT-5 mini", isCustom: false },
  ],
};

const cline: ProviderOption = {
  id: "cline",
  label: "Cline",
  models: [{ slug: "cline/claude-sonnet", name: "Claude Sonnet" }],
};

const kilo: ProviderOption = {
  id: "kilo-code",
  label: "Kilo Code",
  models: [
    { slug: "unorouter/deepseek-v4.1", name: "DeepSeek V4.1" },
    { slug: "tokenrouter/deepseek-v4.1-free", name: "DeepSeek V4.1 Free" },
  ],
};

describe("switching an agent's provider", () => {
  it("never picks the new provider's first model by list order", () => {
    expect(modelAfterProviderSwitch(cline, kilo, "cline/claude-sonnet")).toBe("");
    expect(
      providerSwitchPatch(
        {
          providerInstanceId: "cline",
          providerLabel: "Cline",
          model: "cline/claude-sonnet",
          harness: "ACP",
        },
        "kilo-code",
        [cline, kilo],
      ),
    ).toEqual({
      providerInstanceId: "kilo-code",
      providerLabel: "Kilo Code",
      model: "",
      harness: "Kilo Code",
    });
  });

  it("keeps a model the new provider offers under the same name", () => {
    const kiloWithSonnet: ProviderOption = {
      ...kilo,
      models: [{ slug: "kilo/claude-sonnet", name: "Claude Sonnet" }, ...kilo.models],
    };
    expect(modelAfterProviderSwitch(cline, kiloWithSonnet, "cline/claude-sonnet")).toBe(
      "kilo/claude-sonnet",
    );
  });

  it("leaves the same or an unknown provider alone", () => {
    expect(
      providerSwitchPatch(
        { providerInstanceId: "cline", providerLabel: "Cline", model: "m", harness: "Cline" },
        "cline",
        [cline, kilo],
      ),
    ).toBeNull();
    expect(
      providerSwitchPatch(
        { providerInstanceId: "cline", providerLabel: "Cline", model: "m", harness: "Cline" },
        "gone",
        [cline, kilo],
      ),
    ).toBeNull();
  });
});

describe("a model that is gone", () => {
  it("is reported once the providers and their models are known", () => {
    expect(isModelMissing([provider], provider.id, provider.models[0]!.slug)).toBe(false);
    expect(isModelMissing([provider], provider.id, "gone")).toBe(true);
    expect(isModelMissing([provider], "gone", "any")).toBe(true);
  });

  it("is not reported while they load", () => {
    expect(isModelMissing([], provider.id, "any")).toBe(false);
    expect(isModelMissing([{ ...provider, models: [] }], provider.id, "any")).toBe(false);
  });
});

describe("agent draft validation", () => {
  it("starts a custom configuration with an empty role", () => {
    const draft = initialAgentDraft(provider);
    expect(draft.role).toBe("");
    expect(draft.instructions).toBe("");
    expect(draft.tools).toBe("");
  });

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

  it("maps each issue to the wizard step that owns it", () => {
    expect(agentDraftIssueStep("name")).toBe("basics");
    expect(agentDraftIssueStep("provider")).toBe("model");
    expect(agentDraftIssueStep("model")).toBe("model");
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
        avatar: "🦊",
        effort: "high",
        executionMode: "autonomous",
        instructions: "Review every change.",
        parentId: "parent-1",
      }),
    );
    const draft = agentDraftFromAgent(agent);
    expect(draft.name).toBe(agent.name);
    expect(draft.role).toBe(agent.role);
    expect(draft.avatar).toBe("🦊");
    expect(draft.effort).toBe("high");
    expect(draft.executionMode).toBe("autonomous");
    expect(draft.instructions).toBe(agent.instructions);
    expect(draft.providerInstanceId).toBe(agent.providerInstanceId);
    expect(draft.model).toBe(agent.model);
    expect(draft.parentId).toBe(agent.parentId);

    const patch = agentPatchFromDraft(draft);
    expect(patch).toMatchObject({
      name: agent.name,
      role: agent.role,
      avatar: "🦊",
      effort: "high",
      executionMode: "autonomous",
      instructions: agent.instructions,
      providerInstanceId: agent.providerInstanceId,
      model: agent.model,
      parentId: agent.parentId,
    });
  });

  it("keeps an empty job title empty instead of inventing one", () => {
    const agent = buildAgentFromDraft(initialAgentDraft(provider, { name: "Reviewer" }));
    expect(agent.role).toBe("");
    expect(agentPatchFromDraft(agentDraftFromAgent(agent)).role).toBe("");
  });
});

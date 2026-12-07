import { describe, expect, it } from "vite-plus/test";

import type { ProviderOption } from "./agentForm";
import {
  agentHarnessLabel,
  modelLabelForSlug,
  modelOptionLabel,
  modelOptionSearchText,
  modelOptionTriggerLabel,
} from "./agentModelLabels";

const providers: ReadonlyArray<ProviderOption> = [
  {
    id: "1",
    label: "Kilo Code",
    models: [
      {
        slug: "1/deepseek/deepseek-v4.1-flash",
        name: "tokenrouter/deepseek/deepseek-v4.1-flash",
        shortName: "DeepSeek V4.1 Flash",
        subProvider: "tokenrouter",
        isCustom: false,
      },
      {
        slug: "1/custom/local",
        name: "my/local-model",
        isCustom: true,
      },
    ],
  },
];

describe("agent model labels", () => {
  it("shows the same friendly name the chat page uses", () => {
    expect(modelOptionLabel(providers[0]!.models[0]!)).toBe("deepseek/deepseek-v4.1-flash");
    expect(modelOptionTriggerLabel(providers[0]!.models[0]!)).toBe("DeepSeek V4.1 Flash");
  });

  it("searches by label, slug, short name and sub-provider", () => {
    const text = modelOptionSearchText(providers[0]!.models[0]!);
    expect(text).toContain("deepseek");
    expect(text).toContain("1/deepseek/deepseek-v4.1-flash");
    expect(text).toContain("tokenrouter");
  });

  it("maps a stored slug to the friendly label", () => {
    expect(modelLabelForSlug(providers, "1", "1/deepseek/deepseek-v4.1-flash")).toBe(
      "deepseek/deepseek-v4.1-flash",
    );
    expect(modelLabelForSlug(providers, "1", "1/custom/local")).toBe("my/local-model");
  });

  it("falls back for a legacy slug that left the catalog", () => {
    expect(modelLabelForSlug(providers, "1", "retired/model-1")).toBe("retired/model-1");
    expect(modelLabelForSlug(providers, "missing", "")).toBe("");
  });
});

describe("agentHarnessLabel", () => {
  it("uses the provider's label so team rows match the standalone agent", () => {
    expect(agentHarnessLabel({ providerLabel: "Cline", harness: "ACP" })).toBe("Cline");
    expect(agentHarnessLabel({ providerLabel: " Codex ", harness: "ACP" })).toBe("Codex");
  });

  it("falls back to the stored harness when there is no provider label", () => {
    expect(agentHarnessLabel({ providerLabel: "  ", harness: "Kilo Code" })).toBe("Kilo Code");
    expect(agentHarnessLabel({ providerLabel: "", harness: "" })).toBe("");
  });
});

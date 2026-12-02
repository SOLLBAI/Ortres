import { ProviderInstanceId } from "@t3tools/contracts";
import { describe, expect, it } from "vite-plus/test";
import { rankFrequentlyUsedModels } from "./modelFrequency.ts";

const codex = ProviderInstanceId.make("codex");
const claude = ProviderInstanceId.make("claude");

describe("rankFrequentlyUsedModels", () => {
  const available = new Set(["opus", "sonnet", "haiku", "gpt-5", "gpt-5-mini"]);

  it("ranks a harness's models by count, then recency, and caps the section", () => {
    const ranked = rankFrequentlyUsedModels({
      provider: codex,
      availableSlugs: available,
      usage: [
        { provider: codex, model: "opus", count: 2, lastUsedAt: 10 },
        { provider: codex, model: "sonnet", count: 2, lastUsedAt: 20 },
        { provider: codex, model: "gpt-5", count: 7, lastUsedAt: 5 },
        { provider: codex, model: "gpt-5-mini", count: 1, lastUsedAt: 30 },
        { provider: codex, model: "haiku", count: 1, lastUsedAt: 40 },
        { provider: codex, model: "claude", count: 9, lastUsedAt: 50 },
      ],
    });
    expect(ranked).toEqual(["gpt-5", "sonnet", "opus", "haiku", "gpt-5-mini"]);
  });

  it("never mixes another harness's tally in", () => {
    const ranked = rankFrequentlyUsedModels({
      provider: claude,
      availableSlugs: available,
      usage: [
        { provider: codex, model: "gpt-5", count: 10, lastUsedAt: 10 },
        { provider: claude, model: "opus", count: 1, lastUsedAt: 5 },
      ],
    });
    expect(ranked).toEqual(["opus"]);
  });

  it("hides models the harness no longer offers or the picker excludes", () => {
    const ranked = rankFrequentlyUsedModels({
      provider: codex,
      availableSlugs: new Set(["gpt-5"]),
      excludedSlugs: new Set(["gpt-5"]),
      usage: [
        { provider: codex, model: "gpt-5", count: 5, lastUsedAt: 10 },
        { provider: codex, model: "removed", count: 4, lastUsedAt: 10 },
      ],
    });
    expect(ranked).toEqual([]);
  });

  it("is empty until there is usage history", () => {
    expect(
      rankFrequentlyUsedModels({ provider: codex, availableSlugs: available, usage: [] }),
    ).toEqual([]);
  });
});

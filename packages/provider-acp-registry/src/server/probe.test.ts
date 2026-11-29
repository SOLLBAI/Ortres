import { describe, expect, it } from "vite-plus/test";

import { normalizeAcpRegistryLiveConfiguration } from "./probe.ts";

function modelOption(values: ReadonlyArray<string>, currentValue: string) {
  return {
    id: "model",
    name: "Model",
    category: "model",
    type: "select" as const,
    currentValue,
    options: values.map((value) => ({ value, name: value })),
  };
}

describe("normalizeAcpRegistryLiveConfiguration", () => {
  it("keeps a catalog larger than the old 256-model cap", () => {
    const values = Array.from({ length: 300 }, (_, index) => `model-${index}`);

    const result = normalizeAcpRegistryLiveConfiguration([modelOption(values, "model-299")]);

    expect(result.models).toHaveLength(300);
    expect(result.models.some((model) => model.id === "model-299")).toBe(true);
  });

  it("keeps the current model when the catalog is truncated at the cap", () => {
    const values = Array.from({ length: 600 }, (_, index) => `model-${index}`);

    const result = normalizeAcpRegistryLiveConfiguration([modelOption(values, "model-599")]);

    expect(result.models).toHaveLength(512);
    expect(result.models.at(-1)?.id).toBe("model-599");
  });
});

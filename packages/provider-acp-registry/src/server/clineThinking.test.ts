import {
  CLINE_THINKING_OPTION_ID,
  ProviderInstanceId,
  type ModelSelection,
} from "@t3tools/contracts";
import { describe, expect, it } from "@effect/vitest";

import { clineThinkingForSelection } from "./adapter.ts";

const instanceId = ProviderInstanceId.make("cline_test");

/** Two threads share this instance; only their selections differ. */
const selection = (thinking?: string): ModelSelection =>
  ({
    instanceId,
    model: "cline-model",
    ...(thinking === undefined
      ? {}
      : { options: [{ id: CLINE_THINKING_OPTION_ID, value: thinking }] }),
  }) as ModelSelection;

describe("clineThinkingForSelection", () => {
  it("gives each session of one instance its own level, in any order", () => {
    expect(clineThinkingForSelection(selection("high"), "medium")).toBe("high");
    expect(clineThinkingForSelection(selection("low"), "medium")).toBe("low");
    // Re-reading the first session is unaffected by the second one's level.
    expect(clineThinkingForSelection(selection("high"), "medium")).toBe("high");
  });

  it("falls back to the instance default for an unset or unknown level", () => {
    expect(clineThinkingForSelection(selection("default"), "medium")).toBe("medium");
    expect(clineThinkingForSelection(selection("turbo"), "medium")).toBe("medium");
    expect(clineThinkingForSelection(selection(), "medium")).toBe("medium");
    expect(clineThinkingForSelection(null, "medium")).toBe("medium");
  });
});

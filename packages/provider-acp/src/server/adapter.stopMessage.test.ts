import { describe, expect, it } from "vite-plus/test";

import { acpUnfinishedStopMessage } from "./adapter.ts";

describe("acpUnfinishedStopMessage", () => {
  it("does not blame the agent for a provider filter on a refusal stop", () => {
    expect(acpUnfinishedStopMessage("refusal")).toBe(
      "The provider blocked or refused this reply. Try again or switch the model.",
    );
  });

  it("keeps the other unfinished stop messages and ignores normal stops", () => {
    expect(acpUnfinishedStopMessage("max_tokens")).toBe(
      "The agent stopped because its reply reached the output token limit.",
    );
    expect(acpUnfinishedStopMessage("max_turn_requests")).toBe(
      "The agent stopped because it reached its request limit for this turn.",
    );
    expect(acpUnfinishedStopMessage("end_turn")).toBeUndefined();
    expect(acpUnfinishedStopMessage(undefined)).toBeUndefined();
  });
});

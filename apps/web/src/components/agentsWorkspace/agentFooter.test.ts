import { describe, expect, it } from "vite-plus/test";

import { agentFooterState } from "./agentFooter";

describe("agentFooterState", () => {
  it("shows Next and a disabled Back on the first step", () => {
    expect(agentFooterState(0, 5)).toEqual({
      isFirstStep: true,
      isLastStep: false,
      showNext: true,
      showCancel: false,
      showSubmit: false,
    });
  });

  it("shows Next on a middle step", () => {
    expect(agentFooterState(2, 5)).toEqual({
      isFirstStep: false,
      isLastStep: false,
      showNext: true,
      showCancel: false,
      showSubmit: false,
    });
  });

  it("replaces Next with Cancel and the submit on the last step", () => {
    expect(agentFooterState(4, 5)).toEqual({
      isFirstStep: false,
      isLastStep: true,
      showNext: false,
      showCancel: true,
      showSubmit: true,
    });
  });
});

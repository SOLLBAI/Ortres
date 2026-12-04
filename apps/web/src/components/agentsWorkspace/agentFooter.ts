export interface AgentFooterState {
  readonly isFirstStep: boolean;
  readonly isLastStep: boolean;
  readonly showNext: boolean;
  readonly showCancel: boolean;
  readonly showSubmit: boolean;
}

/** The agent footer shows Next on every step but only offers Cancel and the submit on the last. */
export function agentFooterState(stepIndex: number, totalSteps: number): AgentFooterState {
  const isFirstStep = stepIndex === 0;
  const isLastStep = stepIndex === totalSteps - 1;
  return {
    isFirstStep,
    isLastStep,
    showNext: !isLastStep,
    showCancel: isLastStep,
    showSubmit: isLastStep,
  };
}

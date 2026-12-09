import type {
  ProviderOptionDescriptor,
  ProviderOptionSelections,
  ServerProvider,
} from "@t3tools/contracts";
import { isReasoningSelect } from "@t3tools/client-runtime/model-traits";

import { getProviderModelCapabilities } from "~/providerModels";

import type { WorkspaceAgent } from "./types";

export type ReasoningEffortDescriptor = Extract<
  ProviderOptionDescriptor,
  { readonly type: "select" }
>;

/** The model's reasoning control, when it has one, so effort can be shown and applied. */
export function reasoningEffortDescriptor(
  providers: ReadonlyArray<ServerProvider>,
  providerInstanceId: string,
  model: string,
): ReasoningEffortDescriptor | null {
  const provider = providers.find((candidate) => candidate.instanceId === providerInstanceId);
  if (provider === undefined) return null;
  const capabilities = getProviderModelCapabilities(provider.models, model, provider.driver);
  return capabilities.optionDescriptors?.find(isReasoningSelect) ?? null;
}

/** The model-selection options that carry an agent's saved effort into its next turn. */
export function agentEffortSelection(
  providers: ReadonlyArray<ServerProvider>,
  agent: Pick<WorkspaceAgent, "providerInstanceId" | "model" | "effort">,
): ProviderOptionSelections | undefined {
  const effort = agent.effort?.trim();
  if (effort === undefined || effort.length === 0) return undefined;
  const descriptor = reasoningEffortDescriptor(providers, agent.providerInstanceId, agent.model);
  if (descriptor === null) return undefined;
  if (!descriptor.options.some((option) => option.id === effort)) return undefined;
  return [{ id: descriptor.id, value: effort }];
}

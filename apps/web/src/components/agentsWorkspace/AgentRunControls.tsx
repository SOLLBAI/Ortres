import type { ServerProvider } from "@t3tools/contracts";
import { useGT, useMessages } from "gt-react";
import { useState } from "react";

import { Select, SelectItem, SelectPopup, SelectTrigger, SelectValue } from "../ui/select";
import { runtimeModeConfig } from "../chat/runtimeModeConfig";
import { providerSwitchPatch, type ProviderOption } from "./agentForm";
import { reasoningEffortDescriptor } from "./agentEffort";
import { runtimeModeForExecutionMode } from "./executionMode";
import { ModelPicker } from "./ModelPicker";
import { executionModeOptions } from "./workspaceData";
import type { WorkspaceAgent } from "./types";

/**
 * Compact provider/model/effort/access controls for an agent's own chat. Changes are written to
 * the workspace agent, so the next turn picks them up; the provider and model lock while it works.
 */
export function AgentRunControls({
  agent,
  providers,
  providerOptions,
  modelLocked,
  disabled = false,
  onChange,
}: {
  readonly agent: WorkspaceAgent;
  readonly providers: ReadonlyArray<ServerProvider>;
  readonly providerOptions: ReadonlyArray<ProviderOption>;
  readonly modelLocked: boolean;
  readonly disabled?: boolean;
  readonly onChange: (patch: Partial<WorkspaceAgent>) => void;
}) {
  const gt = useGT();
  const messages = useMessages();
  const [changed, setChanged] = useState(false);
  const selectedProvider = providerOptions.find((option) => option.id === agent.providerInstanceId);
  const effortDescriptor = reasoningEffortDescriptor(
    providers,
    agent.providerInstanceId,
    agent.model,
  );
  const effortValue =
    agent.effort ||
    effortDescriptor?.currentValue ||
    effortDescriptor?.options.find((option) => option.isDefault)?.id ||
    "";
  const change = (patch: Partial<WorkspaceAgent>) => {
    setChanged(true);
    onChange(patch);
  };

  return (
    <div className="mb-2 flex flex-wrap items-center gap-1.5 text-3xs text-muted-foreground">
      <Select
        value={agent.providerInstanceId}
        disabled={disabled || modelLocked}
        onValueChange={(value) => {
          if (value === null) return;
          const patch = providerSwitchPatch(agent, value, providerOptions);
          if (patch !== null) change(patch);
        }}
      >
        <SelectTrigger size="sm" className="h-7 max-w-40" aria-label={gt("Provider")}>
          <SelectValue>{agent.providerLabel}</SelectValue>
        </SelectTrigger>
        <SelectPopup>
          {providerOptions.map((option) => (
            <SelectItem key={option.id} value={option.id}>
              {option.label}
            </SelectItem>
          ))}
        </SelectPopup>
      </Select>
      <div className="w-44 max-w-full">
        <ModelPicker
          models={selectedProvider?.models ?? []}
          value={agent.model}
          disabled={disabled || modelLocked}
          placeholder={gt("Choose a model.")}
          onChange={(model) => change({ model })}
          ariaLabel={gt("Model")}
        />
      </div>
      {effortDescriptor === null ? null : (
        <Select
          value={effortValue}
          disabled={disabled}
          onValueChange={(value) => {
            if (value !== null) change({ effort: value });
          }}
        >
          <SelectTrigger size="sm" className="h-7 max-w-32" aria-label={gt("Reasoning effort")}>
            <SelectValue>
              {effortDescriptor.options.find((option) => option.id === effortValue)?.label ??
                gt("Effort")}
            </SelectValue>
          </SelectTrigger>
          <SelectPopup>
            {effortDescriptor.options.map((option) => (
              <SelectItem key={option.id} value={option.id}>
                {option.label}
              </SelectItem>
            ))}
          </SelectPopup>
        </Select>
      )}
      <Select
        value={agent.executionMode}
        disabled={disabled}
        onValueChange={(value) => {
          if (value !== null) {
            change({ executionMode: value as WorkspaceAgent["executionMode"] });
          }
        }}
      >
        <SelectTrigger size="sm" className="h-7 max-w-40" aria-label={gt("Access mode")}>
          <SelectValue>
            {messages(runtimeModeConfig[runtimeModeForExecutionMode(agent.executionMode)].label)}
          </SelectValue>
        </SelectTrigger>
        <SelectPopup>
          {executionModeOptions.map((mode) => (
            <SelectItem key={mode} value={mode}>
              {messages(runtimeModeConfig[runtimeModeForExecutionMode(mode)].label)}
            </SelectItem>
          ))}
        </SelectPopup>
      </Select>
      {modelLocked ? (
        <span className="text-4xs text-muted-foreground">
          {gt("Provider and model are locked while this agent works.")}
        </span>
      ) : changed ? (
        <span className="text-4xs text-muted-foreground">
          {gt("Applies from the next message.")}
        </span>
      ) : null}
    </div>
  );
}

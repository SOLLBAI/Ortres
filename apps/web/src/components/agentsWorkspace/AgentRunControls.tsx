import type { EnvironmentId, ProviderInstanceId, ServerProvider } from "@ortres/contracts";
import { useGT, useMessages } from "gt-react";
import { ChevronDownIcon, GaugeIcon } from "lucide-react";
import { useState } from "react";

import { deriveProviderInstanceEntries } from "~/providerInstances";
import { ComposerControl, ComposerControlIcon } from "../chat/ComposerControl";
import { ProviderModelPicker } from "../chat/ProviderModelPicker";
import { runtimeModeConfig } from "../chat/runtimeModeConfig";
import {
  Menu,
  MenuPopup,
  MenuRadioGroup,
  MenuRadioItem,
  MenuRadioItemIndicator,
  MenuTrigger,
} from "../ui/menu";
import { Button } from "../ui/button";
import { providerSwitchPatch, type ProviderOption } from "./agentForm";
import { reasoningEffortDescriptor, type ReasoningEffortDescriptor } from "./agentEffort";
import { runtimeModeForExecutionMode } from "./executionMode";
import { executionModeOptions } from "./workspaceData";
import type { WorkspaceAgent } from "./types";

/**
 * Provider, model and effort for an agent's own chat, in the same compact controls the chat
 * session composer uses. Changes go to the workspace agent, so its next turn picks them up; the
 * provider and model lock while it works.
 */
export function AgentModelControls({
  agent,
  providers,
  providerOptions,
  environmentId = null,
  workspaceCwd = null,
  modelLocked,
  disabled = false,
  onChange,
}: {
  readonly agent: WorkspaceAgent;
  readonly providers: ReadonlyArray<ServerProvider>;
  readonly providerOptions: ReadonlyArray<ProviderOption>;
  readonly environmentId?: EnvironmentId | null;
  readonly workspaceCwd?: string | null;
  readonly modelLocked: boolean;
  readonly disabled?: boolean;
  readonly onChange: (patch: Partial<WorkspaceAgent>) => void;
}) {
  const gt = useGT();
  const [changed, setChanged] = useState(false);
  const entries = deriveProviderInstanceEntries(providers);
  const modelOptionsByInstance = new Map(entries.map((entry) => [entry.instanceId, entry.models]));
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
  const locked = disabled || modelLocked;
  const change = (patch: Partial<WorkspaceAgent>) => {
    setChanged(true);
    onChange(patch);
  };

  return (
    <div data-agent-model-controls className="flex min-w-0 shrink items-center gap-0.5">
      <ProviderModelPicker
        environmentId={environmentId}
        workspaceCwd={workspaceCwd}
        activeInstanceId={agent.providerInstanceId as ProviderInstanceId}
        model={agent.model}
        lockedProvider={null}
        instanceEntries={entries}
        modelOptionsByInstance={modelOptionsByInstance}
        size="sm"
        isComposerOwned
        disabled={locked}
        popupAlign="end"
        triggerClassName="group/model-trigger min-w-0 max-w-44"
        onInstanceModelChange={(instanceId, model) => {
          if (instanceId === agent.providerInstanceId) {
            change({ model });
            return;
          }
          const patch = providerSwitchPatch(agent, instanceId, providerOptions);
          if (patch !== null) change({ ...patch, ...(model === "" ? {} : { model }) });
        }}
      />
      {effortDescriptor === null ? null : (
        <AgentEffortMenu
          descriptor={effortDescriptor}
          value={effortValue}
          disabled={disabled}
          onChange={(effort) => change({ effort })}
        />
      )}
      {modelLocked ? (
        <span className="min-w-0 max-w-48 truncate ps-1 text-4xs text-muted-foreground">
          {gt("Provider and model are locked while this agent works.")}
        </span>
      ) : changed ? (
        <span className="min-w-0 max-w-48 truncate ps-1 text-4xs text-muted-foreground">
          {gt("Applies from the next message.")}
        </span>
      ) : null}
    </div>
  );
}

/** The reasoning level as a small gauge button, like the chat session composer's effort chip. */
export function AgentEffortMenu({
  descriptor,
  value,
  disabled,
  onChange,
}: {
  readonly descriptor: ReasoningEffortDescriptor;
  readonly value: string;
  readonly disabled: boolean;
  readonly onChange: (effort: string) => void;
}) {
  const gt = useGT();
  const messages = useMessages();
  const current = descriptor.options.find((option) => option.id === value);
  return (
    <Menu>
      <MenuTrigger
        render={
          <ComposerControl
            size="sm"
            disabled={disabled}
            aria-label={gt("Reasoning effort: {level}", {
              level: current?.label ?? messages(descriptor.label),
            })}
            className="shrink-0 whitespace-nowrap"
          />
        }
      >
        <ComposerControlIcon icon={GaugeIcon} size="sm" />
        <span data-composer-control-label>{current?.label ?? gt("Effort")}</span>
      </MenuTrigger>
      <MenuPopup align="end" side="top" className="w-56">
        <MenuRadioGroup
          aria-label={gt("Reasoning effort")}
          value={value}
          onValueChange={(next) => {
            if (next !== value) onChange(next);
          }}
        >
          {descriptor.options.map((option) => (
            <MenuRadioItem key={option.id} value={option.id} closeOnClick>
              <span className="flex-1 truncate">{option.label}</span>
              {option.isDefault ? (
                <span className="text-muted-foreground/70 text-xs">
                  {gt("Default", { $context: "marks the default option" })}
                </span>
              ) : null}
              <MenuRadioItemIndicator />
            </MenuRadioItem>
          ))}
        </MenuRadioGroup>
      </MenuPopup>
    </Menu>
  );
}

/**
 * Access mode as a small menu on the composer's footer line, beside the project picker, instead
 * of a full-size select above the composer.
 */
export function AgentAccessMenu({
  executionMode,
  disabled = false,
  onChange,
}: {
  readonly executionMode: WorkspaceAgent["executionMode"];
  readonly disabled?: boolean;
  readonly onChange: (mode: WorkspaceAgent["executionMode"]) => void;
}) {
  const gt = useGT();
  const messages = useMessages();
  const [changed, setChanged] = useState(false);
  const current = runtimeModeConfig[runtimeModeForExecutionMode(executionMode)];
  const CurrentIcon = current.icon;
  return (
    <>
      <Menu>
        <MenuTrigger
          aria-label={gt("Access mode: {mode}", { mode: messages(current.label) })}
          disabled={disabled}
          render={<Button size="xs" variant="ghost" />}
        >
          <span className="flex min-w-0 max-w-40 items-center gap-1">
            <CurrentIcon className="size-3 shrink-0 opacity-60" />
            <span className="truncate">{messages(current.label)}</span>
            <ChevronDownIcon className="size-3 shrink-0 opacity-60" />
          </span>
        </MenuTrigger>
        <MenuPopup align="start" side="top" className="w-56">
          <MenuRadioGroup
            aria-label={gt("Access mode")}
            value={executionMode}
            onValueChange={(next) => {
              if (next === executionMode) return;
              setChanged(true);
              onChange(next as WorkspaceAgent["executionMode"]);
            }}
          >
            {executionModeOptions.map((mode) => {
              const option = runtimeModeConfig[runtimeModeForExecutionMode(mode)];
              const OptionIcon = option.icon;
              return (
                <MenuRadioItem key={mode} value={mode} closeOnClick>
                  <OptionIcon className="size-3.5 shrink-0" />
                  <span className="flex-1 truncate">{messages(option.label)}</span>
                  <MenuRadioItemIndicator />
                </MenuRadioItem>
              );
            })}
          </MenuRadioGroup>
        </MenuPopup>
      </Menu>
      {changed ? (
        <span className="shrink-0 text-4xs text-muted-foreground">
          {gt("Applies from the next message.")}
        </span>
      ) : null}
    </>
  );
}

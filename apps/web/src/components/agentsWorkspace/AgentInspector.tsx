import type { EnvironmentId, MarketplaceItem, ServerProvider } from "@ortres/contracts";
import { BotIcon, Settings2Icon, SquarePenIcon } from "lucide-react";
import { msg, T, useGT, useMessages } from "gt-react";
import type { ReactNode } from "react";

import { Button } from "../ui/button";
import { Input } from "../ui/input";
import { Select, SelectItem, SelectPopup, SelectTrigger, SelectValue } from "../ui/select";
import { Textarea } from "../ui/textarea";
import {
  TASK_STATUS_LABELS,
  type WorkspaceAgent,
  type WorkspaceGroup,
  type WorkspaceTask,
} from "./types";
import { AccessLevelPicker } from "./AccessLevelPicker";
import { reasoningEffortDescriptor } from "./agentEffort";
import { ColorField } from "./ColorField";
import { SettingsGroup } from "./SettingsGroup";
import { installedMarketplaceItems } from "../marketplace/marketplace.logic";
import {
  capabilityEntries,
  enabledMcpTools,
  isToolOfServer,
  mcpToolKey,
  parseMcpToolKey,
} from "./capabilitySelection";
import { ModelPicker } from "./ModelPicker";
import { MultiSelectPicker, type MultiSelectOption } from "./MultiSelectPicker";
import type { InspectorTab } from "./useAgentsWorkspace";
import { isModelMissing, providerSwitchPatch, type ProviderOption } from "./agentForm";
import { DEFAULT_DELEGATION_DEPTH, roleTemplates } from "./workspaceData";

export interface AgentInspectorBodyProps {
  agent: WorkspaceAgent;
  /** Shows the save-as-agent-profile action when the agent belongs to a server environment. */
  environmentId?: EnvironmentId | undefined;
  tab: InspectorTab;
  providerOptions: ReadonlyArray<ProviderOption>;
  marketplaceItems: ReadonlyArray<MarketplaceItem>;
  /** The project whose scoped marketplace installs apply; null when the panel has no project. */
  projectId?: string | null | undefined;
  /** A failed catalog read, shown in place of the capability pickers so it can be retried. */
  marketplaceError?: string | null | undefined;
  /** The catalog is still loading; the pickers would otherwise look empty. */
  marketplaceLoading?: boolean | undefined;
  onRetryMarketplace?: (() => void) | undefined;
  tasks: ReadonlyArray<{
    id: string;
    title: string;
    status: WorkspaceTask["status"];
    progress: number;
    result: string;
  }>;
  onUpdate: (patch: Partial<WorkspaceAgent>) => void;
  /** Server providers, for the model's reasoning effort choices. */
  providers?: ReadonlyArray<ServerProvider> | undefined;
  /** The agent's team, so the access level can show and follow the team default. */
  group?: WorkspaceGroup | null | undefined;
  /** Agents this one may be nested under. */
  parentOptions?: ReadonlyArray<Pick<WorkspaceAgent, "id" | "name">> | undefined;
  /** The instructions are edited locally so the window can save them with its footer. */
  instructions: string;
  onInstructionsChange: (value: string) => void;
}

export const AGENT_TABS: ReadonlyArray<{
  id: InspectorTab;
  label: string;
  icon: typeof BotIcon;
  hint: string;
}> = [
  {
    id: "context",
    label: msg("Instructions"),
    icon: SquarePenIcon,
    hint: msg("What this agent should do and what it specialises in."),
  },
  {
    id: "tasks",
    label: msg("Tasks"),
    icon: BotIcon,
    hint: msg("Work assigned to this agent and how far it got."),
  },
  {
    id: "settings",
    label: msg("Settings"),
    icon: Settings2Icon,
    hint: msg("Who it is, which AI runs it, and what it may use."),
  },
];

const FIELD_LABEL_CLASS = "text-xs font-medium text-foreground";
const FIELD_HINT_CLASS = "text-xs leading-relaxed text-muted-foreground";

function Field({ label, hint, children }: { label: string; hint?: string; children: ReactNode }) {
  return (
    <div className="grid min-w-0 grid-cols-[minmax(0,1fr)] gap-1.5">
      <label className="grid min-w-0 grid-cols-[minmax(0,1fr)] gap-1.5">
        <span className={FIELD_LABEL_CLASS}>{label}</span>
        {children}
      </label>
      {hint === undefined ? null : <span className={FIELD_HINT_CLASS}>{hint}</span>}
    </div>
  );
}

/**
 * Same caption as Field for controls that name themselves (comboboxes): a wrapping label
 * swallows the first click on a trigger button inside it.
 */
function CaptionField({
  label,
  hint,
  children,
}: {
  label: string;
  hint?: string;
  children: ReactNode;
}) {
  return (
    <div className="grid min-w-0 grid-cols-[minmax(0,1fr)] gap-1.5">
      <span className={FIELD_LABEL_CLASS}>{label}</span>
      {children}
      {hint === undefined ? null : <span className={FIELD_HINT_CLASS}>{hint}</span>}
    </div>
  );
}

function uniqueOptions(ids: ReadonlyArray<string>): ReadonlyArray<MultiSelectOption> {
  return [...new Set(ids)].map((id) => ({ id, label: id }));
}

/** The selected tab of Agent details. The window around it owns the rail, header and footer. */
export function AgentInspectorBody(props: AgentInspectorBodyProps) {
  const gt = useGT();
  const messages = useMessages();
  const agent = props.agent;
  const provider = props.providerOptions.find((option) => option.id === agent.providerInstanceId);
  const effortDescriptor = reasoningEffortDescriptor(
    props.providers ?? [],
    agent.providerInstanceId,
    agent.model,
  );
  const effortValue =
    agent.effort ||
    effortDescriptor?.currentValue ||
    effortDescriptor?.options.find((option) => option.isDefault)?.id ||
    "";
  // Older saved tabs (chat, worktree, files) are gone; they open on the instructions.
  const activeTab = AGENT_TABS.some((candidate) => candidate.id === props.tab)
    ? props.tab
    : "settings";
  const scope = { projectId: props.projectId ?? null, agentId: agent.id };
  const marketplaceSkills = installedMarketplaceItems(props.marketplaceItems, "skill", scope);
  const marketplaceMcpServers = installedMarketplaceItems(props.marketplaceItems, "mcp", scope);
  const marketplaceIntegrations = installedMarketplaceItems(
    props.marketplaceItems,
    "integration",
    scope,
  );

  const skillOptions = capabilityEntries(
    marketplaceSkills.map((item) => ({ id: item.name, label: item.name })),
    agent.skills,
  );
  const mcpServerOptions = capabilityEntries(
    marketplaceMcpServers.map((item) => ({ id: item.id, label: item.name })),
    agent.mcpServers ?? [],
  );
  const availableToolOptions = marketplaceMcpServers.flatMap((item) =>
    enabledMcpTools(item).map((tool) => ({
      id: mcpToolKey(item.id, tool.name),
      label: tool.name,
    })),
  );
  const mcpToolOptions = capabilityEntries(availableToolOptions, agent.mcpTools ?? []).map(
    (entry) => ({
      ...entry,
      label: entry.unavailable ? (parseMcpToolKey(entry.id)?.toolName ?? entry.id) : entry.label,
    }),
  );
  const integrationOptions = capabilityEntries(
    marketplaceIntegrations.map((item) => ({ id: item.id, label: item.name })),
    agent.integrations ?? [],
  );
  // The harness's tools, plus whatever this agent already has, so older saved values still show.
  const toolOptions = uniqueOptions([
    ...roleTemplates.flatMap((template) => template.tools),
    ...agent.tools,
  ]);
  /** The enabled tools of one MCP server, so removing the server drops only its tools. */
  const mcpToolsOf = (serverId: string): ReadonlyArray<string> =>
    marketplaceMcpServers
      .find((item) => item.id === serverId)
      ?.installation?.tools?.filter((tool) => tool.enabled)
      .map((tool) => mcpToolKey(serverId, tool.name)) ?? [];

  const toolCount =
    agent.tools.length +
    agent.skills.length +
    (agent.mcpServers?.length ?? 0) +
    (agent.integrations?.length ?? 0);
  // While the catalog loads, everything looks unavailable.
  const toolsNeedAttention =
    props.marketplaceError != null ||
    (props.marketplaceLoading !== true &&
      [skillOptions, mcpServerOptions, mcpToolOptions, integrationOptions].some((options) =>
        options.some((option) => option.unavailable),
      ));
  const advancedChanged =
    agent.worktree !== "" ||
    agent.maxDelegationDepth !== DEFAULT_DELEGATION_DEPTH ||
    (agent.harness !== agent.providerLabel && agent.harness !== provider?.label);

  // Beside the create form's frame the content gets its width, so it is one column.
  return (
    <div className="mx-auto grid w-full max-w-2xl min-w-0 gap-4">
      {activeTab === "context" ? (
        <div className="grid min-w-0 gap-3">
          <Field label={gt("Instructions")}>
            <Textarea
              size="compact"
              className="min-h-40"
              value={props.instructions}
              onChange={(event) => props.onInstructionsChange(event.target.value)}
            />
          </Field>
          <Field label={gt("Best at")}>
            <Input
              size="compact"
              value={agent.specialization}
              onValueChange={(value) => props.onUpdate({ specialization: value })}
            />
          </Field>
        </div>
      ) : null}

      {activeTab === "tasks" ? (
        <div className="grid gap-2">
          {props.tasks.length === 0 ? (
            <p className="rounded-lg border border-dashed border-border p-3 text-2xs text-muted-foreground">
              <T>No tasks yet.</T>
            </p>
          ) : (
            props.tasks.map((task) => (
              <div
                key={task.id}
                className="rounded-lg border border-border bg-muted/50 px-2.5 py-2"
              >
                <div className="flex items-center justify-between gap-2 text-2xs">
                  <span className="truncate text-muted-foreground">{task.title}</span>
                  <span className="shrink-0 text-4xs text-muted-foreground">
                    {messages(TASK_STATUS_LABELS[task.status])}
                  </span>
                </div>
                <div className="mt-1 h-1 overflow-hidden rounded-full bg-muted">
                  <div
                    className="h-full rounded-full"
                    style={{ width: `${task.progress}%`, backgroundColor: agent.color }}
                  />
                </div>
                {task.result ? (
                  <p className="mt-1 truncate text-3xs text-muted-foreground">{task.result}</p>
                ) : null}
              </div>
            ))
          )}
        </div>
      ) : null}

      {activeTab === "settings" ? (
        <div className="grid min-w-0 grid-cols-[minmax(0,1fr)] gap-4">
          <SettingsGroup title={gt("About")}>
            <Field label={gt("Name")}>
              <Input
                size="compact"
                value={agent.name}
                onValueChange={(value) => props.onUpdate({ name: value })}
              />
            </Field>
            <Field label={gt("Job title (optional)")} hint={gt("Shown under the name.")}>
              <Input
                size="compact"
                value={agent.role}
                aria-label={gt("Job title (optional)")}
                placeholder={gt("e.g. Backend developer, Code reviewer, Content writer")}
                onValueChange={(value) => props.onUpdate({ role: value })}
              />
            </Field>
            <Field label={gt("Description")}>
              <Textarea
                size="compact"
                className="min-h-16"
                value={agent.description ?? ""}
                placeholder={gt("What it does, so teammates know when to ask it")}
                onChange={(event) => props.onUpdate({ description: event.target.value })}
              />
            </Field>
            <ColorField
              label={gt("Agent color")}
              value={agent.color}
              onChange={(color) => props.onUpdate({ color })}
            />
          </SettingsGroup>

          <SettingsGroup
            title={gt("Model and access")}
            hint={gt("Which AI it uses and what it may do.")}
            status={
              isModelMissing(props.providerOptions, agent.providerInstanceId, agent.model)
                ? { label: gt("Needs attention"), invalid: true }
                : agent.effort || (props.group != null && agent.followsTeamAccess !== true)
                  ? { label: gt("Changed") }
                  : undefined
            }
            collapsible
          >
            <Field label={gt("Provider")}>
              <Select
                value={agent.providerInstanceId}
                onValueChange={(value) => {
                  if (value === null) return;
                  const patch = providerSwitchPatch(agent, value, props.providerOptions);
                  if (patch !== null) props.onUpdate(patch);
                }}
              >
                <SelectTrigger size="sm">
                  <SelectValue>{agent.providerLabel}</SelectValue>
                </SelectTrigger>
                <SelectPopup>
                  {props.providerOptions.map((option) => (
                    <SelectItem key={option.id} value={option.id}>
                      {option.label}
                    </SelectItem>
                  ))}
                </SelectPopup>
              </Select>
            </Field>
            <Field label={gt("Model")}>
              <ModelPicker
                models={provider?.models ?? []}
                value={agent.model}
                placeholder={gt("Choose a model.")}
                onChange={(model) => props.onUpdate({ model })}
                ariaLabel={gt("Model")}
              />
            </Field>
            {effortDescriptor === null ? null : (
              <Field label={gt("Reasoning effort")}>
                <Select
                  value={effortValue}
                  onValueChange={(value) => {
                    if (value !== null) props.onUpdate({ effort: value });
                  }}
                >
                  <SelectTrigger size="sm">
                    <SelectValue placeholder={gt("Choose effort")}>
                      {effortDescriptor.options.find((option) => option.id === effortValue)
                        ?.label ?? gt("Choose effort")}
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
              </Field>
            )}
            {props.environmentId === undefined ? null : (
              <CaptionField
                label={gt("Access mode")}
                hint={gt("What it may do without asking you.")}
              >
                <AccessLevelPicker
                  agent={agent}
                  group={props.group ?? null}
                  environmentId={props.environmentId}
                  disabled={false}
                  onChange={(patch) => props.onUpdate(patch)}
                />
              </CaptionField>
            )}
          </SettingsGroup>

          <SettingsGroup
            title={gt("Tools and skills")}
            hint={gt("Extra things this agent can use.")}
            status={
              toolsNeedAttention
                ? { label: gt("Needs attention"), invalid: true }
                : toolCount > 0
                  ? { label: gt("{count} selected", { count: toolCount }) }
                  : undefined
            }
            collapsible
          >
            <CaptionField label={gt("Tools")}>
              <MultiSelectPicker
                options={toolOptions}
                selected={agent.tools}
                onChange={(tools) => props.onUpdate({ tools: [...tools] })}
                placeholder={gt("No tools available")}
                triggerLabel={gt("Tools")}
              />
            </CaptionField>
            {props.marketplaceError != null ? (
              <div className="rounded-lg border border-destructive/40 bg-destructive/5 p-2.5">
                <p role="alert" className="text-2xs text-destructive">
                  {props.marketplaceError}
                </p>
                {props.onRetryMarketplace === undefined ? null : (
                  <Button
                    size="xs"
                    variant="outline"
                    className="mt-2"
                    onClick={props.onRetryMarketplace}
                  >
                    <T>Retry</T>
                  </Button>
                )}
              </div>
            ) : props.marketplaceLoading === true ? (
              <p className="text-2xs text-muted-foreground">
                <T>Loading installed skills and MCP servers…</T>
              </p>
            ) : (
              <>
                <CaptionField label={gt("Skills")}>
                  <MultiSelectPicker
                    options={skillOptions}
                    selected={agent.skills}
                    onChange={(skills) => props.onUpdate({ skills: [...skills] })}
                    placeholder={gt("None installed")}
                    triggerLabel={gt("Skills")}
                  />
                </CaptionField>
                <CaptionField label={gt("MCP servers")}>
                  <MultiSelectPicker
                    options={mcpServerOptions}
                    selected={agent.mcpServers ?? []}
                    onChange={(servers) => {
                      const kept = new Set(servers);
                      // Tools of servers that were just removed go with them, even when the
                      // server itself is no longer in the marketplace.
                      const removed = (agent.mcpServers ?? []).filter((id) => !kept.has(id));
                      props.onUpdate({
                        mcpServers: [...servers],
                        mcpTools: (agent.mcpTools ?? []).filter(
                          (tool) =>
                            !removed.some(
                              (id) => isToolOfServer(tool, id) || mcpToolsOf(id).includes(tool),
                            ),
                        ),
                      });
                    }}
                    placeholder={gt("None installed")}
                    triggerLabel={gt("MCP servers")}
                  />
                </CaptionField>
                <CaptionField label={gt("MCP tools")}>
                  <MultiSelectPicker
                    options={mcpToolOptions}
                    selected={agent.mcpTools ?? []}
                    onChange={(tools) => props.onUpdate({ mcpTools: [...tools] })}
                    placeholder={gt("None installed")}
                    triggerLabel={gt("MCP tools")}
                  />
                </CaptionField>
                <CaptionField label={gt("Integrations")}>
                  <MultiSelectPicker
                    options={integrationOptions}
                    selected={agent.integrations ?? []}
                    onChange={(integrations) => props.onUpdate({ integrations: [...integrations] })}
                    placeholder={gt("None connected")}
                    triggerLabel={gt("Integrations")}
                  />
                </CaptionField>
              </>
            )}
          </SettingsGroup>

          <SettingsGroup
            title={gt("Advanced")}
            hint={gt("Most agents never need these.")}
            status={advancedChanged ? { label: gt("Changed") } : undefined}
            collapsible
          >
            <Field
              label={gt("Harness")}
              hint={gt("The program that runs this agent. Changing the provider sets it.")}
            >
              <Input
                size="compact"
                value={agent.harness}
                onValueChange={(value) => props.onUpdate({ harness: value })}
              />
            </Field>
            <Field
              label={gt("Worktree")}
              hint={gt(
                "A separate folder for this agent's edits. Leave empty to let the team decide.",
              )}
            >
              <Input
                size="compact"
                value={agent.worktree}
                placeholder={gt("Optional worktree path")}
                onValueChange={(value) => props.onUpdate({ worktree: value })}
              />
            </Field>
            <Field
              label={gt("Delegation depth")}
              hint={gt("How many levels of helper agents this agent may start.")}
            >
              <Input
                size="compact"
                type="number"
                min={0}
                max={8}
                value={agent.maxDelegationDepth}
                onValueChange={(value) =>
                  props.onUpdate({ maxDelegationDepth: Number(value) || 0 })
                }
              />
            </Field>
            {props.parentOptions === undefined ? null : (
              <Field label={gt("Parent")}>
                <Select
                  value={agent.parentId ?? "root"}
                  onValueChange={(value) =>
                    props.onUpdate({
                      parentId: value === null || value === "root" ? null : value,
                    })
                  }
                >
                  <SelectTrigger size="sm">
                    <SelectValue>
                      {agent.parentId == null
                        ? gt("Root agent")
                        : (props.parentOptions.find((option) => option.id === agent.parentId)
                            ?.name ?? gt("Parent agent"))}
                    </SelectValue>
                  </SelectTrigger>
                  <SelectPopup>
                    <SelectItem value="root">{gt("Root agent")}</SelectItem>
                    {props.parentOptions
                      .filter((option) => option.id !== agent.id)
                      .map((option) => (
                        <SelectItem key={option.id} value={option.id}>
                          {option.name}
                        </SelectItem>
                      ))}
                  </SelectPopup>
                </Select>
              </Field>
            )}
          </SettingsGroup>
        </div>
      ) : null}
    </div>
  );
}

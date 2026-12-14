import type { EnvironmentId, MarketplaceItem, ServerProvider } from "@ortres/contracts";
import { BotIcon, Settings2Icon, SquarePenIcon, Trash2Icon } from "lucide-react";
import { msg, T, useGT, useMessages } from "gt-react";
import { useState, type ReactNode } from "react";

import { Button } from "../ui/button";
import { Input } from "../ui/input";
import { Popover, PopoverClose, PopoverPopup, PopoverTrigger } from "../ui/popover";
import { Select, SelectItem, SelectPopup, SelectTrigger, SelectValue } from "../ui/select";
import { Textarea } from "../ui/textarea";
import {
  AGENT_STATUS_LABELS,
  AGENT_STATUS_TONES,
  TASK_STATUS_LABELS,
  type AgentStatus,
  type WorkspaceAgent,
  type WorkspaceGroup,
  type WorkspaceTask,
} from "./types";
import { AccessLevelPicker } from "./AccessLevelPicker";
import { reasoningEffortDescriptor } from "./agentEffort";
import { ColorField } from "./ColorField";
import { AvatarPicker } from "./AvatarPicker";
import { SettingsGroup } from "./SettingsGroup";
import { WorkspaceAgentProfileButton } from "./WorkspaceAgentProfileButton";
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
import { providerSwitchPatch, type ProviderOption } from "./agentForm";
import { roleTemplates } from "./workspaceData";

interface AgentInspectorProps {
  agent: WorkspaceAgent | null;
  /** Shows the save-as-agent-profile action when the agent belongs to a server environment. */
  environmentId?: EnvironmentId | undefined;
  tab: InspectorTab;
  providerOptions: ReadonlyArray<ProviderOption>;
  marketplaceItems: ReadonlyArray<MarketplaceItem>;
  /** The project whose scoped marketplace installs apply; null when the panel has no project. */
  projectId?: string | null;
  /** A failed catalog read, shown in place of the capability pickers so it can be retried. */
  marketplaceError?: string | null;
  /** The catalog is still loading; the pickers would otherwise look empty. */
  marketplaceLoading?: boolean;
  onRetryMarketplace?: (() => void) | undefined;
  tasks: ReadonlyArray<{
    id: string;
    title: string;
    status: WorkspaceTask["status"];
    progress: number;
    result: string;
  }>;
  /** Set when the agent cannot be deleted, such as a team member. */
  deleteDisabledReason?: string | undefined;
  onDelete: () => void;
  onTabChange: (tab: InspectorTab) => void;
  onUpdate: (patch: Partial<WorkspaceAgent>) => void;
  /** Server providers, for the model's reasoning effort choices. */
  providers?: ReadonlyArray<ServerProvider> | undefined;
  /** The agent's team, so the access level can show and follow the team default. */
  group?: WorkspaceGroup | null | undefined;
  /** Agents this one may be nested under. */
  parentOptions?: ReadonlyArray<Pick<WorkspaceAgent, "id" | "name">> | undefined;
}

const TABS: ReadonlyArray<{
  id: InspectorTab;
  label: string;
  icon: typeof BotIcon;
}> = [
  { id: "context", label: msg("Instructions"), icon: SquarePenIcon },
  { id: "tasks", label: msg("Tasks"), icon: BotIcon },
  { id: "settings", label: msg("Settings"), icon: Settings2Icon },
];

/** Statuses where the agent is actually working; the header badge is hidden otherwise. */
const WORKING_STATUSES: ReadonlySet<AgentStatus> = new Set([
  "planning",
  "running",
  "waiting",
  "blocked",
]);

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

export function AgentInspector(props: AgentInspectorProps) {
  const gt = useGT();
  const messages = useMessages();
  const [avatarOpen, setAvatarOpen] = useState(false);
  const [avatarDraft, setAvatarDraft] = useState<string | undefined>(undefined);

  if (props.agent === null) {
    return (
      <aside className="flex h-full min-h-0 w-full min-w-0 flex-col border-l border-border bg-background">
        <div className="grid flex-1 place-items-center p-8 text-center">
          <div>
            <span className="mx-auto grid size-10 place-items-center rounded-xl border border-border bg-muted/60">
              <BotIcon className="size-5 text-muted-foreground" />
            </span>
            <p className="mt-3 text-xs font-medium text-muted-foreground">
              <T>Select an agent</T>
            </p>
            <p className="mt-1 text-2xs leading-relaxed text-muted-foreground">
              <T>Open an agent to see its tasks and change its instructions and settings.</T>
            </p>
          </div>
        </div>
      </aside>
    );
  }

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
  const activeTab = TABS.some((candidate) => candidate.id === props.tab) ? props.tab : "settings";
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

  const saveAvatar = (next: string | undefined) => {
    props.onUpdate({ avatar: next });
    setAvatarOpen(false);
  };

  return (
    <aside className="flex h-full min-h-0 w-full min-w-0 flex-col border-l border-border bg-background">
      <header className="border-b border-border px-4 py-3">
        <div className="flex items-start gap-2.5">
          <Popover
            open={avatarOpen}
            onOpenChange={(open) => {
              setAvatarOpen(open);
              // The picker edits a draft; it starts from the avatar already saved.
              if (open) setAvatarDraft(agent.avatar);
            }}
          >
            <PopoverTrigger
              render={
                <Button
                  type="button"
                  variant="ghost"
                  size="icon-lg"
                  aria-label={gt("Change avatar")}
                />
              }
            >
              <AgentAvatarBadge name={agent.name} color={agent.color} avatar={agent.avatar} />
            </PopoverTrigger>
            <PopoverPopup width="md" align="end" padding="compact">
              <div className="grid gap-3">
                <p className={FIELD_LABEL_CLASS}>
                  <T>Avatar</T>
                </p>
                <AvatarPicker
                  name={agent.name}
                  color={agent.color}
                  value={avatarDraft}
                  onChange={setAvatarDraft}
                />
                <div className="flex justify-end gap-1">
                  <PopoverClose
                    render={
                      <Button size="xs" variant="ghost">
                        <T>Cancel</T>
                      </Button>
                    }
                  />
                  <Button size="xs" onClick={() => saveAvatar(avatarDraft)}>
                    <T>Save</T>
                  </Button>
                </div>
              </div>
            </PopoverPopup>
          </Popover>
          <div className="min-w-0 flex-1">
            <h2 className="truncate text-sm font-semibold text-foreground">{agent.name}</h2>
            <p className="truncate text-3xs uppercase tracking-widest text-muted-foreground">
              {agent.role}
            </p>
          </div>
          {WORKING_STATUSES.has(agent.status) ? (
            <span
              className="mt-0.5 flex shrink-0 items-center gap-1 rounded-full border border-border px-2 py-0.5 text-4xs"
              style={{ color: AGENT_STATUS_TONES[agent.status] }}
            >
              <span
                className="size-1.5 rounded-full"
                style={{ backgroundColor: AGENT_STATUS_TONES[agent.status] }}
              />
              {messages(AGENT_STATUS_LABELS[agent.status])}
            </span>
          ) : null}
        </div>
        <div className="mt-3 flex items-center gap-1">
          {props.environmentId ? (
            <WorkspaceAgentProfileButton
              agent={agent}
              environmentId={props.environmentId}
              onLinked={(profileId) => props.onUpdate({ profileId })}
            />
          ) : null}
          <Button
            size="icon"
            variant="ghost-muted"
            aria-label={gt("Delete agent")}
            disabled={props.deleteDisabledReason !== undefined}
            title={props.deleteDisabledReason}
            onClick={props.onDelete}
          >
            <Trash2Icon className="size-3.5" />
          </Button>
        </div>
        {agent.status === "running" && agent.currentTask.trim() !== "" ? (
          // What it is doing now; finished work lives in the Tasks tab.
          <p className="mt-2 line-clamp-2 text-3xs text-muted-foreground">
            {gt("Working on: {task}", { task: agent.currentTask })}
          </p>
        ) : null}
      </header>

      <div className="flex min-h-0 flex-1 flex-col">
        <nav className="flex shrink-0 gap-0.5 overflow-x-auto border-b border-border px-2 py-1.5">
          {TABS.map((tab) => (
            <button
              key={tab.id}
              type="button"
              className={
                activeTab === tab.id
                  ? "flex shrink-0 items-center gap-1 rounded-md bg-muted px-2 py-1 text-3xs font-medium text-foreground"
                  : "flex shrink-0 items-center gap-1 rounded-md px-2 py-1 text-3xs font-medium text-muted-foreground hover:bg-muted/60 hover:text-muted-foreground"
              }
              onClick={() => props.onTabChange(tab.id)}
            >
              <tab.icon className="size-3" />
              {messages(tab.label)}
            </button>
          ))}
        </nav>

        <div
          data-slot="agent-inspector-scroll"
          className="min-h-0 flex-1 overflow-x-hidden overflow-y-auto p-3"
        >
          {activeTab === "context" ? (
            <div className="grid min-w-0 gap-3">
              <Field label={gt("System instructions")}>
                <Textarea
                  size="compact"
                  className="min-h-32"
                  value={agent.instructions}
                  onChange={(event) => props.onUpdate({ instructions: event.target.value })}
                />
              </Field>
              <Field label={gt("Specialization")}>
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
                      <span className="shrink-0 text-4xs uppercase tracking-wider text-muted-foreground">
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
            <div className="grid min-w-0 grid-cols-[minmax(0,1fr)] gap-3">
              <SettingsGroup title={gt("About")}>
                <Field label={gt("Name")}>
                  <Input
                    size="compact"
                    value={agent.name}
                    onValueChange={(value) => props.onUpdate({ name: value })}
                  />
                </Field>
                <Field
                  label={gt("Job title (optional)")}
                  hint={gt("Shown under the name. Manager or member is set in the team.")}
                >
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
                hint={gt("Which AI runs this agent and what it may do on its own.")}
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
                    hint={gt("What the agent may do without asking you first.")}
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
                hint={gt("Extra tools, skills and MCP servers this agent may use.")}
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
                        onChange={(integrations) =>
                          props.onUpdate({ integrations: [...integrations] })
                        }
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
      </div>
    </aside>
  );
}

/** The header avatar: the chosen emoji or image, falling back to the initials. */
function AgentAvatarBadge({
  name,
  color,
  avatar,
}: {
  name: string;
  color: string;
  avatar?: string | undefined;
}) {
  const image = avatar?.startsWith("data:") === true ? avatar : null;
  return (
    <span
      className="grid size-9 shrink-0 place-items-center overflow-hidden rounded-lg text-2xs font-semibold text-foreground"
      style={{ backgroundColor: `color-mix(in srgb, ${color} 30%, var(--card))` }}
    >
      {image === null ? (
        (avatar ?? name.slice(0, 2).toUpperCase())
      ) : (
        <img src={image} alt="" className="size-full object-cover" />
      )}
    </span>
  );
}

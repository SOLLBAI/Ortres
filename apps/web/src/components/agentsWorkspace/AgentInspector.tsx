import type { EnvironmentId, MarketplaceItem } from "@t3tools/contracts";
import {
  BotIcon,
  CirclePauseIcon,
  CirclePlayIcon,
  FilesIcon,
  MessageSquareIcon,
  Settings2Icon,
  SquarePenIcon,
  Trash2Icon,
  WaypointsIcon,
} from "lucide-react";
import { msg, T, useGT } from "gt-react";
import { useState, type ReactNode } from "react";

import { Button } from "../ui/button";
import { Checkbox } from "../ui/checkbox";
import { Input } from "../ui/input";
import { Select, SelectItem, SelectPopup, SelectTrigger, SelectValue } from "../ui/select";
import { Textarea } from "../ui/textarea";
import { AGENT_STATUS_LABELS, AGENT_STATUS_TONES, type WorkspaceAgent } from "./types";
import { workspaceMessageText } from "./groupChat";
import { AvatarPicker } from "./AvatarPicker";
import { executionModeOptions, memoryOptions } from "./workspaceData";
import { WorkspaceAgentProfileButton } from "./WorkspaceAgentProfileButton";
import { installedMarketplaceItems } from "../marketplace/marketplace.logic";
import type { InspectorTab } from "./useAgentsWorkspace";

interface ProviderOption {
  readonly id: string;
  readonly label: string;
  readonly models: ReadonlyArray<string>;
}

interface AgentInspectorProps {
  agent: WorkspaceAgent | null;
  /** Shows the save-as-agent-profile action when the agent belongs to a server environment. */
  environmentId?: EnvironmentId | undefined;
  tab: InspectorTab;
  projectTitle: string;
  workspaceRoot: string;
  providerOptions: ReadonlyArray<ProviderOption>;
  marketplaceItems: ReadonlyArray<MarketplaceItem>;
  messages: ReadonlyArray<{
    id: string;
    role: "user" | "agent" | "system";
    text: string;
    at: string;
  }>;
  tasks: ReadonlyArray<{
    id: string;
    title: string;
    status: string;
    progress: number;
    result: string;
  }>;
  onAddMessage: (text: string) => void;
  onAddChild: () => void;
  /** Set when the agent cannot be deleted, such as a team member. */
  deleteDisabledReason?: string | undefined;
  onDelete: () => void;
  onPause: () => void;
  onRun: () => void;
  onTabChange: (tab: InspectorTab) => void;
  onUpdate: (patch: Partial<WorkspaceAgent>) => void;
}

const TABS: ReadonlyArray<{ id: InspectorTab; label: string; icon: typeof BotIcon }> = [
  { id: "chat", label: msg("Chat"), icon: MessageSquareIcon },
  { id: "context", label: msg("Context"), icon: SquarePenIcon },
  { id: "worktree", label: msg("Worktree"), icon: WaypointsIcon },
  { id: "files", label: msg("Files"), icon: FilesIcon },
  { id: "tasks", label: msg("Tasks"), icon: BotIcon },
  { id: "settings", label: msg("Settings"), icon: Settings2Icon },
];

function Field({ label, children }: { label: string; children: ReactNode }) {
  return (
    <label className="grid gap-1">
      <span className="text-3xs font-medium uppercase tracking-widest text-muted-foreground">
        {label}
      </span>
      {children}
    </label>
  );
}

function ListEditor({
  label,
  values,
  onChange,
}: {
  label: string;
  values: ReadonlyArray<string>;
  onChange: (values: ReadonlyArray<string>) => void;
}) {
  return (
    <Field label={label}>
      <Input
        size="sm"
        value={values.join(", ")}
        onValueChange={(value) =>
          onChange(
            value
              .split(",")
              .map((item) => item.trim())
              .filter(Boolean),
          )
        }
      />
    </Field>
  );
}

export function AgentInspector(props: AgentInspectorProps) {
  const gt = useGT();
  const [draft, setDraft] = useState("");

  if (props.agent === null) {
    return (
      <aside className="flex w-[340px] shrink-0 flex-col border-l border-border bg-background">
        <div className="grid flex-1 place-items-center p-8 text-center">
          <div>
            <span className="mx-auto grid size-10 place-items-center rounded-xl border border-border bg-muted/60">
              <BotIcon className="size-5 text-muted-foreground" />
            </span>
            <p className="mt-3 text-xs font-medium text-muted-foreground">
              <T>Select an agent</T>
            </p>
            <p className="mt-1 text-2xs leading-relaxed text-muted-foreground">
              <T>Open an agent to chat, inspect its worktree, and change its configuration.</T>
            </p>
          </div>
        </div>
      </aside>
    );
  }

  const agent = props.agent;
  const marketplaceSkills = installedMarketplaceItems(props.marketplaceItems, "skill");
  const marketplaceMcpServers = installedMarketplaceItems(props.marketplaceItems, "mcp");
  const marketplaceIntegrations = installedMarketplaceItems(props.marketplaceItems, "integration");

  const toggleSkills = (name: string, checked: boolean) => {
    props.onUpdate({
      skills: checked
        ? [...new Set([...agent.skills, name])]
        : agent.skills.filter((skill) => skill !== name),
    });
  };

  const toggleMcpServer = (item: MarketplaceItem, checked: boolean) => {
    const currentServers = agent.mcpServers ?? [];
    const currentTools = agent.mcpTools ?? [];
    const serverTools = (item.installation?.tools ?? [])
      .filter((tool) => tool.enabled)
      .map((tool) => tool.name);
    props.onUpdate({
      mcpServers: checked
        ? [...new Set([...currentServers, item.id])]
        : currentServers.filter((id) => id !== item.id),
      mcpTools: checked
        ? [...new Set([...currentTools, ...serverTools])]
        : currentTools.filter((name) => !serverTools.includes(name)),
    });
  };

  const toggleMcpTool = (toolName: string, checked: boolean) => {
    const currentTools = agent.mcpTools ?? [];
    props.onUpdate({
      mcpTools: checked
        ? [...new Set([...currentTools, toolName])]
        : currentTools.filter((name) => name !== toolName),
    });
  };

  const toggleIntegration = (itemId: string, checked: boolean) => {
    const current = agent.integrations ?? [];
    props.onUpdate({
      integrations: checked
        ? [...new Set([...current, itemId])]
        : current.filter((id) => id !== itemId),
    });
  };

  return (
    <aside className="flex w-[340px] shrink-0 flex-col border-l border-border bg-background">
      <header className="border-b border-border px-4 py-3">
        <div className="flex items-start gap-2.5">
          <span
            className="grid size-9 shrink-0 place-items-center rounded-lg text-2xs font-semibold text-foreground"
            style={{ backgroundColor: `color-mix(in srgb, ${agent.color} 30%, var(--card))` }}
          >
            {agent.name.slice(0, 2).toUpperCase()}
          </span>
          <div className="min-w-0 flex-1">
            <h2 className="truncate text-sm font-semibold text-foreground">{agent.name}</h2>
            <p className="truncate text-3xs uppercase tracking-widest text-muted-foreground">
              {agent.role}
            </p>
          </div>
          <span
            className="mt-0.5 flex shrink-0 items-center gap-1 rounded-full border border-border px-2 py-0.5 text-4xs"
            style={{ color: AGENT_STATUS_TONES[agent.status] }}
          >
            <span
              className="size-1.5 rounded-full"
              style={{ backgroundColor: AGENT_STATUS_TONES[agent.status] }}
            />
            {AGENT_STATUS_LABELS[agent.status]}
          </span>
        </div>
        <div className="mt-3 flex items-center gap-1">
          <Button size="xs" variant="outline" onClick={props.onRun}>
            <CirclePlayIcon className="size-3.5" />
            {gt("Run")}
          </Button>
          <Button size="xs" variant="outline" onClick={props.onPause}>
            <CirclePauseIcon className="size-3.5" />
            {gt("Pause")}
          </Button>
          <Button size="xs" variant="outline" onClick={props.onAddChild}>
            <BotIcon className="size-3.5" />
            {gt("Child")}
          </Button>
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
        {props.deleteDisabledReason !== undefined ? (
          <p className="mt-2 text-3xs text-muted-foreground">{props.deleteDisabledReason}</p>
        ) : null}
        <div className="mt-3 h-1 overflow-hidden rounded-full bg-muted">
          <div
            className="h-full rounded-full transition-[width] duration-500"
            style={{ width: `${agent.progress}%`, backgroundColor: agent.color }}
          />
        </div>
        <p className="mt-1 flex items-center justify-between text-3xs text-muted-foreground">
          <span className="truncate">{agent.currentTask}</span>
          <span>{agent.progress}%</span>
        </p>
      </header>

      <div className="flex min-h-0 flex-1 flex-col">
        <nav className="flex shrink-0 gap-0.5 overflow-x-auto border-b border-border px-2 py-1.5">
          {TABS.map((tab) => (
            <button
              key={tab.id}
              type="button"
              className={
                props.tab === tab.id
                  ? "flex shrink-0 items-center gap-1 rounded-md bg-muted px-2 py-1 text-3xs font-medium text-foreground"
                  : "flex shrink-0 items-center gap-1 rounded-md px-2 py-1 text-3xs font-medium text-muted-foreground hover:bg-muted/60 hover:text-muted-foreground"
              }
              onClick={() => props.onTabChange(tab.id)}
            >
              <tab.icon className="size-3" />
              {tab.label}
            </button>
          ))}
        </nav>

        <div className="min-h-0 flex-1 overflow-y-auto p-3">
          {props.tab === "chat" ? (
            <div className="flex h-full min-h-0 flex-col gap-2">
              <div className="min-h-0 flex-1 space-y-2 overflow-y-auto">
                {props.messages.length === 0 ? (
                  <p className="rounded-lg border border-dashed border-border p-3 text-2xs text-muted-foreground">
                    <T>Ask for a status update, add instructions, or review a result.</T>
                  </p>
                ) : null}
                {props.messages.map((message) => (
                  <div
                    key={message.id}
                    className={
                      message.role === "user"
                        ? "ml-5 rounded-lg rounded-br-sm bg-muted px-2.5 py-2 text-2xs text-foreground"
                        : "mr-2 rounded-lg border border-border bg-muted px-2.5 py-2 text-2xs text-muted-foreground"
                    }
                  >
                    {workspaceMessageText(message.text)}
                  </div>
                ))}
              </div>
              <form
                className="flex items-center gap-1.5"
                onSubmit={(event) => {
                  event.preventDefault();
                  const text = draft.trim();
                  if (text.length === 0) return;
                  props.onAddMessage(text);
                  setDraft("");
                }}
              >
                <Input
                  size="sm"
                  aria-label={gt("Message agent")}
                  placeholder={gt("Message {agent}", { agent: agent.name })}
                  value={draft}
                  onValueChange={setDraft}
                />
                <Button size="xs" type="submit" variant="outline">
                  {gt("Send")}
                </Button>
              </form>
            </div>
          ) : null}

          {props.tab === "context" ? (
            <div className="grid gap-3">
              <Field label={gt("System instructions")}>
                <Textarea
                  className="min-h-32"
                  value={agent.instructions}
                  onChange={(event) => props.onUpdate({ instructions: event.target.value })}
                />
              </Field>
              <Field label={gt("Specialization")}>
                <Input
                  size="sm"
                  value={agent.specialization}
                  onValueChange={(value) => props.onUpdate({ specialization: value })}
                />
              </Field>
              <div className="grid grid-cols-2 gap-2 text-3xs">
                <div className="rounded-lg border border-border bg-muted/50 p-2">
                  <p className="text-muted-foreground">
                    <T>Project</T>
                  </p>
                  <p className="truncate text-muted-foreground">{props.projectTitle}</p>
                </div>
                <div className="rounded-lg border border-border bg-muted/50 p-2">
                  <p className="text-muted-foreground">
                    <T>Memory</T>
                  </p>
                  <p className="capitalize text-muted-foreground">{agent.memory}</p>
                </div>
                <div className="rounded-lg border border-border bg-muted/50 p-2">
                  <p className="text-muted-foreground">
                    <T>Delegation depth</T>
                  </p>
                  <p className="text-muted-foreground">
                    {agent.maxDelegationDepth}{" "}
                    <span className="text-muted-foreground">
                      <T>levels</T>
                    </span>
                  </p>
                </div>
                <div className="rounded-lg border border-border bg-muted/50 p-2">
                  <p className="text-muted-foreground">
                    <T>Parent</T>
                  </p>
                  <p className="truncate text-muted-foreground">
                    {agent.parentId ? gt("Assigned") : gt("Root agent")}
                  </p>
                </div>
              </div>
            </div>
          ) : null}

          {props.tab === "worktree" ? (
            <div className="grid gap-3">
              <Field label={gt("Worktree")}>
                <Input
                  size="sm"
                  value={agent.worktree}
                  placeholder={props.workspaceRoot}
                  onValueChange={(value) => props.onUpdate({ worktree: value })}
                />
              </Field>
              <div className="rounded-lg border border-border bg-muted/50 p-3 text-2xs text-foreground/60">
                <p className="flex items-center justify-between">
                  <span>
                    <T>Branch</T>
                  </span>
                  <span className="text-muted-foreground">{gt("Not created")}</span>
                </p>
                <p className="mt-2 flex items-center justify-between">
                  <span>
                    <T>Changes</T>
                  </span>
                  <span className="text-muted-foreground">0</span>
                </p>
                <p className="mt-2 flex items-center justify-between">
                  <span>
                    <T>Status</T>
                  </span>
                  <span className="text-primary">
                    <T>Clean</T>
                  </span>
                </p>
              </div>
              <p className="text-3xs leading-relaxed text-muted-foreground">
                <T>
                  Worktrees are attached when the agent starts a real thread. This workspace tracks
                  the assignment without creating branches.
                </T>
              </p>
            </div>
          ) : null}

          {props.tab === "files" ? (
            <div className="grid gap-2">
              {agent.artifacts.length === 0 ? (
                <p className="rounded-lg border border-dashed border-border p-3 text-2xs text-muted-foreground">
                  <T>No generated artifacts yet. Run the agent to collect results.</T>
                </p>
              ) : (
                agent.artifacts.map((artifact) => (
                  <div
                    key={artifact}
                    className="flex items-center gap-2 rounded-lg border border-border bg-muted/50 px-2.5 py-2 text-2xs text-muted-foreground"
                  >
                    <FilesIcon className="size-3.5 text-muted-foreground" />
                    <span className="truncate">{artifact}</span>
                  </div>
                ))
              )}
            </div>
          ) : null}

          {props.tab === "tasks" ? (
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
                        {task.status}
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

          {props.tab === "settings" ? (
            <div className="grid gap-2.5">
              <Field label={gt("Name")}>
                <Input
                  size="sm"
                  value={agent.name}
                  onValueChange={(value) => props.onUpdate({ name: value })}
                />
              </Field>
              <div className="grid gap-1">
                <span className="text-3xs font-medium uppercase tracking-widest text-muted-foreground">
                  {gt("Avatar")}
                </span>
                <AvatarPicker
                  name={agent.name}
                  color={agent.color}
                  value={agent.avatar}
                  onChange={(avatar) => props.onUpdate({ avatar })}
                />
              </div>
              <Field label={gt("Role")}>
                <Input
                  size="sm"
                  value={agent.role}
                  onValueChange={(value) => props.onUpdate({ role: value })}
                />
              </Field>
              <Field label={gt("Provider")}>
                <Select
                  value={agent.providerInstanceId}
                  onValueChange={(value) => {
                    if (value === null) return;
                    const next = props.providerOptions.find((option) => option.id === value);
                    props.onUpdate({
                      providerInstanceId: value,
                      providerLabel: next?.label ?? agent.providerLabel,
                      model: next?.models[0] ?? agent.model,
                    });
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
                <Input
                  size="sm"
                  value={agent.model}
                  placeholder={gt("Model ID")}
                  onValueChange={(value) => props.onUpdate({ model: value })}
                />
              </Field>
              <Field label={gt("Harness")}>
                <Input
                  size="sm"
                  value={agent.harness}
                  onValueChange={(value) => props.onUpdate({ harness: value })}
                />
              </Field>
              <Field label={gt("Execution mode")}>
                <Select
                  value={agent.executionMode}
                  onValueChange={(value) => {
                    if (value !== null) {
                      props.onUpdate({
                        executionMode: value as WorkspaceAgent["executionMode"],
                      });
                    }
                  }}
                >
                  <SelectTrigger size="sm">
                    <SelectValue>{agent.executionMode}</SelectValue>
                  </SelectTrigger>
                  <SelectPopup>
                    {executionModeOptions.map((mode) => (
                      <SelectItem key={mode} value={mode}>
                        {mode}
                      </SelectItem>
                    ))}
                  </SelectPopup>
                </Select>
              </Field>
              <Field label={gt("Memory")}>
                <Select
                  value={agent.memory}
                  onValueChange={(value) => {
                    if (value !== null) {
                      props.onUpdate({ memory: value as WorkspaceAgent["memory"] });
                    }
                  }}
                >
                  <SelectTrigger size="sm">
                    <SelectValue>{agent.memory}</SelectValue>
                  </SelectTrigger>
                  <SelectPopup>
                    {memoryOptions.map((memory) => (
                      <SelectItem key={memory} value={memory}>
                        {memory}
                      </SelectItem>
                    ))}
                  </SelectPopup>
                </Select>
              </Field>
              <Field label={gt("Maximum delegation depth")}>
                <Input
                  size="sm"
                  type="number"
                  min={0}
                  max={8}
                  value={agent.maxDelegationDepth}
                  onValueChange={(value) =>
                    props.onUpdate({ maxDelegationDepth: Number(value) || 0 })
                  }
                />
              </Field>
              <ListEditor
                label={gt("Tools")}
                values={agent.tools}
                onChange={(tools) => props.onUpdate({ tools })}
              />
              <ListEditor
                label={gt("Skills")}
                values={agent.skills}
                onChange={(skills) => props.onUpdate({ skills })}
              />
              <div className="space-y-2 rounded-lg border border-border/70 bg-sidebar p-2.5">
                <p className="text-3xs font-medium uppercase tracking-widest text-muted-foreground">
                  <T>Marketplace capabilities</T>
                </p>
                <div className="space-y-1">
                  <p className="text-3xs text-muted-foreground">
                    <T>Skills</T>
                  </p>
                  {marketplaceSkills.length === 0 ? (
                    <p className="text-2xs text-muted-foreground/70">
                      <T>None installed</T>
                    </p>
                  ) : (
                    marketplaceSkills.map((item) => (
                      <label
                        key={item.id}
                        className="flex items-center gap-2 text-2xs text-foreground"
                      >
                        <Checkbox
                          checked={agent.skills.includes(item.name)}
                          onCheckedChange={(checked) => toggleSkills(item.name, checked)}
                        />
                        <span className="truncate">{item.name}</span>
                      </label>
                    ))
                  )}
                </div>
                <div className="space-y-1">
                  <p className="text-3xs text-muted-foreground">
                    <T>MCP servers and tools</T>
                  </p>
                  {marketplaceMcpServers.length === 0 ? (
                    <p className="text-2xs text-muted-foreground/70">
                      <T>None installed</T>
                    </p>
                  ) : (
                    marketplaceMcpServers.map((item) => {
                      const selected = (agent.mcpServers ?? []).includes(item.id);
                      const tools = (item.installation?.tools ?? []).filter((tool) => tool.enabled);
                      return (
                        <div key={item.id}>
                          <label className="flex items-center gap-2 text-2xs text-foreground">
                            <Checkbox
                              checked={selected}
                              onCheckedChange={(checked) => toggleMcpServer(item, checked)}
                            />
                            <span className="min-w-0 flex-1 truncate">{item.name}</span>
                            <span className="text-3xs text-muted-foreground/70">
                              {tools.length}
                            </span>
                          </label>
                          {selected
                            ? tools.map((tool) => (
                                <label
                                  key={tool.name}
                                  className="ms-5 mt-1 flex items-center gap-2 text-3xs text-muted-foreground/80"
                                >
                                  <Checkbox
                                    checked={(agent.mcpTools ?? []).includes(tool.name)}
                                    onCheckedChange={(checked) => toggleMcpTool(tool.name, checked)}
                                  />
                                  <span className="truncate">{tool.name}</span>
                                </label>
                              ))
                            : null}
                        </div>
                      );
                    })
                  )}
                </div>
                <div className="space-y-1">
                  <p className="text-3xs text-muted-foreground">
                    <T>Integrations</T>
                  </p>
                  {marketplaceIntegrations.length === 0 ? (
                    <p className="text-2xs text-muted-foreground/70">
                      <T>None connected</T>
                    </p>
                  ) : (
                    marketplaceIntegrations.map((item) => (
                      <label
                        key={item.id}
                        className="flex items-center gap-2 text-2xs text-foreground"
                      >
                        <Checkbox
                          checked={(agent.integrations ?? []).includes(item.id)}
                          onCheckedChange={(checked) => toggleIntegration(item.id, checked)}
                        />
                        <span className="truncate">{item.name}</span>
                      </label>
                    ))
                  )}
                </div>
              </div>
              <Field label={gt("Status")}>
                <Select
                  value={agent.status}
                  onValueChange={(value) => {
                    if (value !== null) {
                      props.onUpdate({ status: value as WorkspaceAgent["status"] });
                    }
                  }}
                >
                  <SelectTrigger size="sm">
                    <SelectValue>{AGENT_STATUS_LABELS[agent.status]}</SelectValue>
                  </SelectTrigger>
                  <SelectPopup>
                    {(Object.keys(AGENT_STATUS_LABELS) as Array<WorkspaceAgent["status"]>).map(
                      (status) => (
                        <SelectItem key={status} value={status}>
                          {AGENT_STATUS_LABELS[status]}
                        </SelectItem>
                      ),
                    )}
                  </SelectPopup>
                </Select>
              </Field>
            </div>
          ) : null}
        </div>
      </div>
    </aside>
  );
}

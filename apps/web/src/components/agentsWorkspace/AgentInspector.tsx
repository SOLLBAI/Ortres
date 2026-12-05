import type { EnvironmentId, MarketplaceItem } from "@t3tools/contracts";
import { BotIcon, Settings2Icon, SquarePenIcon, Trash2Icon } from "lucide-react";
import { msg, T, useGT } from "gt-react";
import type { ReactNode } from "react";

import { Button } from "../ui/button";
import { Checkbox } from "../ui/checkbox";
import { Input } from "../ui/input";
import { Select, SelectItem, SelectPopup, SelectTrigger, SelectValue } from "../ui/select";
import { Textarea } from "../ui/textarea";
import { AGENT_STATUS_LABELS, AGENT_STATUS_TONES, type WorkspaceAgent } from "./types";
import { AvatarPicker } from "./AvatarPicker";
import { WorkspaceAgentProfileButton } from "./WorkspaceAgentProfileButton";
import { installedMarketplaceItems } from "../marketplace/marketplace.logic";
import type { InspectorTab } from "./useAgentsWorkspace";
import type { ProviderOption } from "./agentForm";
import { ModelPicker } from "./ModelPicker";

interface AgentInspectorProps {
  agent: WorkspaceAgent | null;
  /** Shows the save-as-agent-profile action when the agent belongs to a server environment. */
  environmentId?: EnvironmentId | undefined;
  tab: InspectorTab;
  providerOptions: ReadonlyArray<ProviderOption>;
  marketplaceItems: ReadonlyArray<MarketplaceItem>;
  tasks: ReadonlyArray<{
    id: string;
    title: string;
    status: string;
    progress: number;
    result: string;
  }>;
  /** Set when the agent cannot be deleted, such as a team member. */
  deleteDisabledReason?: string | undefined;
  onDelete: () => void;
  onTabChange: (tab: InspectorTab) => void;
  onUpdate: (patch: Partial<WorkspaceAgent>) => void;
}

const TABS: ReadonlyArray<{ id: InspectorTab; label: string; icon: typeof BotIcon }> = [
  { id: "context", label: msg("Instructions"), icon: SquarePenIcon },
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
  // Older saved tabs (chat, worktree, files) are gone; they open on the instructions.
  const activeTab = TABS.some((candidate) => candidate.id === props.tab) ? props.tab : "context";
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
    <aside className="flex h-full min-h-0 w-full min-w-0 flex-col border-l border-border bg-background">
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
              {tab.label}
            </button>
          ))}
        </nav>

        <div className="min-h-0 flex-1 overflow-y-auto p-3">
          {activeTab === "context" ? (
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

          {activeTab === "settings" ? (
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
              <Field label={gt("Description")}>
                <Textarea
                  className="min-h-16"
                  value={agent.description ?? ""}
                  placeholder={gt("What it does, so teammates know when to ask it")}
                  onChange={(event) => props.onUpdate({ description: event.target.value })}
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
                      model: next?.models[0]?.slug ?? agent.model,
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
                <ModelPicker
                  models={provider?.models ?? []}
                  value={agent.model}
                  placeholder={gt("Model ID")}
                  onChange={(model) => props.onUpdate({ model })}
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

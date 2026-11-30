import type { MarketplaceItem } from "@t3tools/contracts";
import { Wand2Icon } from "lucide-react";
import { msg, T, useGT } from "gt-react";
import { useState } from "react";

import { Button } from "../ui/button";
import { Checkbox } from "../ui/checkbox";
import {
  Dialog,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogPopup,
  DialogTitle,
} from "../ui/dialog";
import { Input } from "../ui/input";
import { Select, SelectItem, SelectPopup, SelectTrigger, SelectValue } from "../ui/select";
import { Textarea } from "../ui/textarea";
import { installedMarketplaceItems } from "../marketplace/marketplace.logic";
import {
  createAgent,
  draftAgentFromDescription,
  executionModeOptions,
  memoryOptions,
  roleTemplates,
} from "./workspaceData";
import type { WorkspaceAgent } from "./types";

interface ProviderOption {
  readonly id: string;
  readonly label: string;
  readonly models: ReadonlyArray<string>;
}

export interface AgentDraft {
  readonly name: string;
  readonly role: string;
  readonly specialization: string;
  readonly instructions: string;
  readonly providerInstanceId: string;
  readonly providerLabel: string;
  readonly model: string;
  readonly harness: string;
  readonly tools: string;
  readonly skills: string;
  readonly mcpServers: ReadonlyArray<string>;
  readonly mcpTools: ReadonlyArray<string>;
  readonly integrations: ReadonlyArray<string>;
  readonly memory: WorkspaceAgent["memory"];
  readonly executionMode: WorkspaceAgent["executionMode"];
  readonly maxDelegationDepth: number;
  readonly parentId: string;
  readonly worktree: string;
}

function initialDraft(defaultProvider: ProviderOption | undefined): AgentDraft {
  return {
    name: "",
    role: msg("Project Manager"),
    specialization: "",
    instructions: roleTemplates[0]!.instructions,
    providerInstanceId: defaultProvider?.id ?? "",
    providerLabel: defaultProvider?.label ?? msg("Default provider"),
    model: defaultProvider?.models[0] ?? "",
    harness: "ACP",
    tools: roleTemplates[0]!.tools.join(", "),
    skills: "",
    mcpServers: [],
    mcpTools: [],
    integrations: [],
    memory: "project",
    executionMode: "supervised",
    maxDelegationDepth: 2,
    parentId: "",
    worktree: "",
  };
}

export function CreateAgentDialog({
  agents,
  defaultParentId,
  marketplaceItems,
  marketplaceLoading,
  onClose,
  onCreate,
  providerOptions,
}: {
  agents: ReadonlyArray<WorkspaceAgent>;
  defaultParentId: string | null;
  marketplaceItems: ReadonlyArray<MarketplaceItem>;
  marketplaceLoading: boolean;
  onClose: () => void;
  onCreate: (agent: WorkspaceAgent) => void;
  providerOptions: ReadonlyArray<ProviderOption>;
}) {
  const gt = useGT();
  const [mode, setMode] = useState<"ai" | "manual">("ai");
  const [description, setDescription] = useState("");
  const [draft, setDraft] = useState<AgentDraft>(() => initialDraft(providerOptions[0]));
  const [templateId, setTemplateId] = useState("");
  const installedTemplates = installedMarketplaceItems(marketplaceItems, "agent-template");
  const installedSkills = installedMarketplaceItems(marketplaceItems, "skill");
  const installedMcpServers = installedMarketplaceItems(marketplaceItems, "mcp");
  const installedIntegrations = installedMarketplaceItems(marketplaceItems, "integration");

  const update = (patch: Partial<AgentDraft>) => setDraft((current) => ({ ...current, ...patch }));

  const applyTemplate = (id: string) => {
    setTemplateId(id);
    const item = installedTemplates.find((candidate) => candidate.id === id);
    const template = item?.agentTemplate;
    if (item === null || item === undefined || template === null || template === undefined) return;
    const skillNames = template.recommendedSkillIds.flatMap((skillId) => {
      const skill = marketplaceItems.find((candidate) => candidate.id === skillId);
      return skill?.installation === null || skill === undefined ? [] : [skill.name];
    });
    const mcpServers = template.suggestedMcpServerIds.filter((serverId) =>
      installedMcpServers.some((server) => server.id === serverId),
    );
    const mcpTools = mcpServers.flatMap((serverId) => {
      const server = installedMcpServers.find((candidate) => candidate.id === serverId);
      return (server?.installation?.tools ?? [])
        .filter((tool) => tool.enabled)
        .map((tool) => tool.name);
    });
    update({
      name: item.name,
      role: template.role,
      specialization: item.summary,
      instructions: template.instructions,
      harness: template.recommendedHarness ?? draft.harness,
      tools: template.recommendedTools.join(", "),
      skills: skillNames.join(", "),
      mcpServers,
      mcpTools,
    });
  };

  const toggleSkill = (name: string, checked: boolean) => {
    const current = draft.skills
      .split(",")
      .map((value) => value.trim())
      .filter(Boolean);
    const next = checked
      ? [...new Set([...current, name])]
      : current.filter((value) => value !== name);
    update({ skills: next.join(", ") });
  };

  const toggleMcpServer = (item: MarketplaceItem, checked: boolean) => {
    const serverTools = (item.installation?.tools ?? [])
      .filter((tool) => tool.enabled)
      .map((tool) => tool.name);
    update({
      mcpServers: checked
        ? [...new Set([...draft.mcpServers, item.id])]
        : draft.mcpServers.filter((id) => id !== item.id),
      mcpTools: checked
        ? [...new Set([...draft.mcpTools, ...serverTools])]
        : draft.mcpTools.filter((name) => !serverTools.includes(name)),
    });
  };

  const toggleMcpTool = (toolName: string, checked: boolean) => {
    update({
      mcpTools: checked
        ? [...new Set([...draft.mcpTools, toolName])]
        : draft.mcpTools.filter((name) => name !== toolName),
    });
  };

  const toggleIntegration = (itemId: string, checked: boolean) => {
    update({
      integrations: checked
        ? [...new Set([...draft.integrations, itemId])]
        : draft.integrations.filter((id) => id !== itemId),
    });
  };

  const generate = () => {
    if (description.trim().length === 0) return;
    const generated = draftAgentFromDescription(description);
    update({
      name: generated.name,
      role: generated.role,
      specialization: generated.specialization,
      instructions: generated.instructions,
      tools: generated.tools.join(", "),
      executionMode: generated.executionMode,
    });
  };

  const save = () => {
    const agent = createAgent({
      name: draft.name.trim() || "New Agent",
      role: draft.role.trim() || "Specialist",
      specialization: draft.specialization.trim(),
      instructions: draft.instructions.trim(),
      providerInstanceId: draft.providerInstanceId,
      providerLabel: draft.providerLabel,
      model: draft.model.trim(),
      harness: draft.harness.trim() || "ACP",
      tools: draft.tools
        .split(",")
        .map((value) => value.trim())
        .filter(Boolean),
      skills: draft.skills
        .split(",")
        .map((value) => value.trim())
        .filter(Boolean),
      mcpServers: draft.mcpServers,
      mcpTools: draft.mcpTools,
      integrations: draft.integrations,
      memory: draft.memory,
      executionMode: draft.executionMode,
      maxDelegationDepth: Math.max(0, Math.min(8, draft.maxDelegationDepth)),
      parentId: draft.parentId || defaultParentId,
      worktree: draft.worktree.trim(),
    });
    onCreate(agent);
    onClose();
  };

  return (
    <Dialog open onOpenChange={(open) => (open ? undefined : onClose())}>
      <DialogPopup className="sm:max-w-2xl">
        <DialogHeader>
          <DialogTitle>
            <T>Create agent</T>
          </DialogTitle>
          <DialogDescription>
            <T>
              Describe the job to draft a configuration, or set every field yourself. The draft is
              local and fully editable.
            </T>
          </DialogDescription>
        </DialogHeader>

        <div className="flex gap-1 rounded-lg border border-border/70 bg-muted/40 p-1">
          {(
            [
              ["ai", gt("Describe the role")],
              ["manual", gt("Manual setup")],
            ] as const
          ).map(([id, label]) => (
            <button
              key={id}
              type="button"
              className={
                mode === id
                  ? "flex-1 rounded-md bg-background px-3 py-1.5 text-xs font-medium shadow-sm"
                  : "flex-1 rounded-md px-3 py-1.5 text-xs font-medium text-muted-foreground hover:text-foreground"
              }
              onClick={() => setMode(id)}
            >
              {label}
            </button>
          ))}
        </div>

        {mode === "ai" ? (
          <div className="grid gap-2">
            <Textarea
              placeholder={gt(
                "Example: Own the API layer, design REST contracts, add integration tests, and coordinate with the frontend agent.",
              )}
              value={description}
              onChange={(event) => setDescription(event.target.value)}
              className="min-h-24"
            />
            <div className="flex items-center justify-between gap-2">
              <p className="text-2xs text-muted-foreground">
                <T>Drafts a starting point; review the fields before saving.</T>
              </p>
              <Button size="sm" variant="outline" onClick={generate} disabled={!description.trim()}>
                <Wand2Icon className="size-3.5" />
                {gt("Generate draft")}
              </Button>
            </div>
          </div>
        ) : null}

        <div className="grid gap-1">
          <span className="text-3xs font-medium uppercase tracking-widest text-muted-foreground">
            <T>Start from installed template</T>
          </span>
          <Select
            value={templateId || "none"}
            onValueChange={(value) => {
              if (value === null || value === "none") {
                setTemplateId("");
                return;
              }
              applyTemplate(value);
            }}
          >
            <SelectTrigger size="sm">
              <SelectValue>
                {templateId
                  ? (installedTemplates.find((item) => item.id === templateId)?.name ??
                    gt("Installed template"))
                  : gt("Blank configuration")}
              </SelectValue>
            </SelectTrigger>
            <SelectPopup>
              <SelectItem value="none">{gt("Blank configuration")}</SelectItem>
              {installedTemplates.map((item) => (
                <SelectItem key={item.id} value={item.id}>
                  {item.name}
                </SelectItem>
              ))}
            </SelectPopup>
          </Select>
        </div>

        <div className="grid gap-3 sm:grid-cols-2">
          <label className="grid gap-1">
            <span className="text-3xs font-medium uppercase tracking-widest text-muted-foreground">
              <T>Name</T>
            </span>
            <Input
              size="sm"
              value={draft.name}
              placeholder={gt("Backend Platform Agent")}
              onValueChange={(value) => update({ name: value })}
            />
          </label>
          <label className="grid gap-1">
            <span className="text-3xs font-medium uppercase tracking-widest text-muted-foreground">
              <T>Role</T>
            </span>
            <Input
              size="sm"
              value={draft.role}
              onValueChange={(value) => update({ role: value })}
            />
          </label>
          <label className="grid gap-1 sm:col-span-2">
            <span className="text-3xs font-medium uppercase tracking-widest text-muted-foreground">
              <T>Specialization</T>
            </span>
            <Input
              size="sm"
              value={draft.specialization}
              placeholder={gt("What this agent owns and when to delegate")}
              onValueChange={(value) => update({ specialization: value })}
            />
          </label>
          <label className="grid gap-1 sm:col-span-2">
            <span className="text-3xs font-medium uppercase tracking-widest text-muted-foreground">
              <T>System instructions</T>
            </span>
            <Textarea
              className="min-h-20"
              value={draft.instructions}
              onChange={(event) => update({ instructions: event.target.value })}
            />
          </label>
          <label className="grid gap-1">
            <span className="text-3xs font-medium uppercase tracking-widest text-muted-foreground">
              <T>Provider</T>
            </span>
            <Select
              value={draft.providerInstanceId}
              onValueChange={(value) => {
                if (value === null) return;
                const option = providerOptions.find((candidate) => candidate.id === value);
                update({
                  providerInstanceId: value,
                  providerLabel: option?.label ?? value,
                  model: option?.models[0] ?? "",
                });
              }}
            >
              <SelectTrigger size="sm">
                <SelectValue>{draft.providerLabel}</SelectValue>
              </SelectTrigger>
              <SelectPopup>
                {providerOptions.map((option) => (
                  <SelectItem key={option.id} value={option.id}>
                    {option.label}
                  </SelectItem>
                ))}
              </SelectPopup>
            </Select>
          </label>
          <label className="grid gap-1">
            <span className="text-3xs font-medium uppercase tracking-widest text-muted-foreground">
              <T>Model</T>
            </span>
            <Input
              size="sm"
              value={draft.model}
              placeholder={gt("Model ID")}
              onValueChange={(value) => update({ model: value })}
            />
          </label>
          <label className="grid gap-1">
            <span className="text-3xs font-medium uppercase tracking-widest text-muted-foreground">
              <T>Harness</T>
            </span>
            <Input
              size="sm"
              value={draft.harness}
              onValueChange={(value) => update({ harness: value })}
            />
          </label>
          <label className="grid gap-1">
            <span className="text-3xs font-medium uppercase tracking-widest text-muted-foreground">
              <T>Parent</T>
            </span>
            <Select
              value={draft.parentId || defaultParentId || "root"}
              onValueChange={(value) =>
                update({ parentId: value === null || value === "root" ? "" : value })
              }
            >
              <SelectTrigger size="sm">
                <SelectValue>
                  {draft.parentId
                    ? (agents.find((agent) => agent.id === draft.parentId)?.name ??
                      gt("Parent agent"))
                    : gt("Root agent")}
                </SelectValue>
              </SelectTrigger>
              <SelectPopup>
                <SelectItem value="root">{gt("Root agent")}</SelectItem>
                {agents.map((agent) => (
                  <SelectItem key={agent.id} value={agent.id}>
                    {agent.name}
                  </SelectItem>
                ))}
              </SelectPopup>
            </Select>
          </label>
          <label className="grid gap-1">
            <span className="text-3xs font-medium uppercase tracking-widest text-muted-foreground">
              <T>Tools</T>
            </span>
            <Input
              size="sm"
              value={draft.tools}
              placeholder={gt("Comma-separated tools")}
              onValueChange={(value) => update({ tools: value })}
            />
          </label>
          <label className="grid gap-1">
            <span className="text-3xs font-medium uppercase tracking-widest text-muted-foreground">
              <T>Skills</T>
            </span>
            <Input
              size="sm"
              value={draft.skills}
              placeholder={gt("Comma-separated skills")}
              onValueChange={(value) => update({ skills: value })}
            />
          </label>
          <label className="grid gap-1">
            <span className="text-3xs font-medium uppercase tracking-widest text-muted-foreground">
              <T>Memory</T>
            </span>
            <Select
              value={draft.memory}
              onValueChange={(value) => {
                if (value !== null) update({ memory: value as WorkspaceAgent["memory"] });
              }}
            >
              <SelectTrigger size="sm">
                <SelectValue>{draft.memory}</SelectValue>
              </SelectTrigger>
              <SelectPopup>
                {memoryOptions.map((memory) => (
                  <SelectItem key={memory} value={memory}>
                    {memory}
                  </SelectItem>
                ))}
              </SelectPopup>
            </Select>
          </label>
          <label className="grid gap-1">
            <span className="text-3xs font-medium uppercase tracking-widest text-muted-foreground">
              <T>Execution mode</T>
            </span>
            <Select
              value={draft.executionMode}
              onValueChange={(value) => {
                if (value !== null) {
                  update({ executionMode: value as WorkspaceAgent["executionMode"] });
                }
              }}
            >
              <SelectTrigger size="sm">
                <SelectValue>{draft.executionMode}</SelectValue>
              </SelectTrigger>
              <SelectPopup>
                {executionModeOptions.map((mode) => (
                  <SelectItem key={mode} value={mode}>
                    {mode}
                  </SelectItem>
                ))}
              </SelectPopup>
            </Select>
          </label>
          <label className="grid gap-1">
            <span className="text-3xs font-medium uppercase tracking-widest text-muted-foreground">
              <T>Maximum delegation depth</T>
            </span>
            <Input
              size="sm"
              type="number"
              min={0}
              max={8}
              value={draft.maxDelegationDepth}
              onValueChange={(value) => update({ maxDelegationDepth: Number(value) || 0 })}
            />
          </label>
          <label className="grid gap-1">
            <span className="text-3xs font-medium uppercase tracking-widest text-muted-foreground">
              <T>Worktree</T>
            </span>
            <Input
              size="sm"
              value={draft.worktree}
              placeholder={gt("Optional worktree path")}
              onValueChange={(value) => update({ worktree: value })}
            />
          </label>
        </div>

        <div className="rounded-xl border border-border/70 bg-muted/20 p-3">
          <div className="mb-2 flex items-center justify-between gap-2">
            <div>
              <p className="text-xs font-semibold text-foreground">
                <T>Marketplace capabilities</T>
              </p>
              <p className="text-2xs text-muted-foreground">
                <T>
                  Installed resources are selectable here; unavailable resources stay in
                  Marketplace.
                </T>
              </p>
            </div>
            {marketplaceLoading ? (
              <span className="text-2xs text-muted-foreground">{gt("Loading…")}</span>
            ) : null}
          </div>

          <div className="grid gap-3 md:grid-cols-3">
            <div className="min-w-0 space-y-1">
              <p className="text-3xs font-medium uppercase tracking-widest text-muted-foreground">
                <T>Skills</T>
              </p>
              {installedSkills.length === 0 ? (
                <p className="text-2xs text-muted-foreground">
                  <T>No installed skills</T>
                </p>
              ) : (
                installedSkills.map((item) => {
                  const checked = draft.skills
                    .split(",")
                    .map((value) => value.trim())
                    .includes(item.name);
                  return (
                    <label
                      key={item.id}
                      className="flex items-center gap-2 rounded-md px-1 py-1 text-xs"
                    >
                      <Checkbox
                        checked={checked}
                        onCheckedChange={(value) => toggleSkill(item.name, value)}
                      />
                      <span className="truncate">{item.name}</span>
                    </label>
                  );
                })
              )}
            </div>

            <div className="min-w-0 space-y-1">
              <p className="text-3xs font-medium uppercase tracking-widest text-muted-foreground">
                <T>MCP servers</T>
              </p>
              {installedMcpServers.length === 0 ? (
                <p className="text-2xs text-muted-foreground">
                  <T>No installed MCP servers</T>
                </p>
              ) : (
                installedMcpServers.map((item) => {
                  const checked = draft.mcpServers.includes(item.id);
                  const tools = (item.installation?.tools ?? []).filter((tool) => tool.enabled);
                  return (
                    <div key={item.id} className="rounded-md px-1 py-1">
                      <label className="flex items-center gap-2 text-xs">
                        <Checkbox
                          checked={checked}
                          onCheckedChange={(value) => toggleMcpServer(item, value)}
                        />
                        <span className="min-w-0 flex-1 truncate">{item.name}</span>
                        <span className="text-3xs text-muted-foreground">{tools.length}</span>
                      </label>
                      {checked && tools.length > 0 ? (
                        <div className="ms-6 mt-1 space-y-1">
                          {tools.map((tool) => (
                            <label
                              key={tool.name}
                              className="flex items-center gap-2 text-2xs text-muted-foreground"
                            >
                              <Checkbox
                                checked={draft.mcpTools.includes(tool.name)}
                                onCheckedChange={(value) => toggleMcpTool(tool.name, value)}
                              />
                              <span className="truncate">{tool.name}</span>
                            </label>
                          ))}
                        </div>
                      ) : null}
                    </div>
                  );
                })
              )}
            </div>

            <div className="min-w-0 space-y-1">
              <p className="text-3xs font-medium uppercase tracking-widest text-muted-foreground">
                <T>Integrations</T>
              </p>
              {installedIntegrations.length === 0 ? (
                <p className="text-2xs text-muted-foreground">
                  <T>No connected integrations</T>
                </p>
              ) : (
                installedIntegrations.map((item) => (
                  <label
                    key={item.id}
                    className="flex items-center gap-2 rounded-md px-1 py-1 text-xs"
                  >
                    <Checkbox
                      checked={draft.integrations.includes(item.id)}
                      onCheckedChange={(value) => toggleIntegration(item.id, value)}
                    />
                    <span className="truncate">{item.name}</span>
                  </label>
                ))
              )}
            </div>
          </div>
        </div>

        <DialogFooter>
          <Button size="sm" variant="ghost-muted" onClick={onClose}>
            {gt("Cancel")}
          </Button>
          <Button size="sm" onClick={save}>
            {gt("Create agent")}
          </Button>
        </DialogFooter>
      </DialogPopup>
    </Dialog>
  );
}

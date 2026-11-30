import type { MarketplaceItem } from "@t3tools/contracts";
import { T, useGT, useMessages } from "gt-react";
import {
  ArrowLeftIcon,
  ArrowRightIcon,
  BotIcon,
  CheckIcon,
  CpuIcon,
  PuzzleIcon,
  SlidersHorizontalIcon,
  UsersIcon,
  Wand2Icon,
  WorkflowIcon,
} from "lucide-react";
import { useState, type ReactNode } from "react";
import { useNavigate } from "@tanstack/react-router";

import { cn } from "~/lib/utils";
import { AppRouteModal, AppRouteModalClose } from "../AppRouteModal";
import { Button } from "../ui/button";
import { Checkbox } from "../ui/checkbox";
import { Input } from "../ui/input";
import { Select, SelectItem, SelectPopup, SelectTrigger, SelectValue } from "../ui/select";
import { Textarea } from "../ui/textarea";
import { installedMarketplaceItems } from "../marketplace/marketplace.logic";
import { buildAgentFromDraft, initialAgentDraft, type AgentDraft } from "./agentForm";
import { useAgentsWorkspaceContext } from "./AgentsWorkspaceContext";
import { AgentAvatar } from "./WorkspaceChrome";
import { ROLE_COLORS, type WorkspaceAgent, type WorkspaceGroup } from "./types";
import {
  createAgent,
  draftAgentFromDescription,
  executionModeOptions,
  memoryOptions,
  newId,
  roleTemplates,
} from "./workspaceData";
import { findWorkspaceTemplate } from "./workspaceTemplates";

type CreateKind = "agent" | "team";
type StepId = "basics" | "model" | "skills" | "behaviour" | "team";

interface TeamMemberDraft {
  readonly key: string;
  readonly name: string;
  readonly role: string;
  readonly specialization: string;
  readonly color: string;
}

const STEPS: ReadonlyArray<{ id: StepId; label: ReactNode }> = [
  { id: "basics", label: <T>Basics</T> },
  { id: "model", label: <T>Model & harness</T> },
  { id: "skills", label: <T>Skills & MCP</T> },
  { id: "behaviour", label: <T>Behaviour</T> },
  { id: "team", label: <T>Team</T> },
];

const STEP_ICONS = {
  basics: BotIcon,
  model: CpuIcon,
  skills: PuzzleIcon,
  behaviour: SlidersHorizontalIcon,
  team: WorkflowIcon,
} as const;

function templateRole(role: string) {
  return roleTemplates.find((template) => template.role === role) ?? roleTemplates[0]!;
}

function makeMember(role: string, index: number): TeamMemberDraft {
  const template = templateRole(role);
  return {
    key: newId(),
    name: role.replace(/\s*Agent$/, "") || role,
    role,
    specialization: template.specialization,
    color: ROLE_COLORS[index % ROLE_COLORS.length] ?? ROLE_COLORS[0]!,
  };
}

export function CreateWorkspaceFrame({
  initialType,
  templateId,
  parentId,
}: {
  initialType: CreateKind | undefined;
  templateId: string | undefined;
  parentId: string | undefined;
}) {
  const gt = useGT();
  const messages = useMessages();
  const navigate = useNavigate();
  const { workspace, providerOptions, marketplace, selectConversation } =
    useAgentsWorkspaceContext();
  const template = findWorkspaceTemplate(templateId);
  const initialKind: CreateKind = initialType ?? template?.kind ?? "agent";
  const firstRole = template?.roles[0] ?? "Project Manager";
  const firstTemplate = templateRole(firstRole);
  const [kind, setKind] = useState<CreateKind>(initialKind);
  const [step, setStep] = useState<StepId>("basics");
  const [draft, setDraft] = useState<AgentDraft>(() =>
    initialAgentDraft(providerOptions[0], {
      name: template?.kind === "agent" ? messages(template.name) : "",
      role: firstRole,
      specialization: firstTemplate.specialization,
      instructions: firstTemplate.instructions,
      tools: firstTemplate.tools.join(", "),
      color: template?.color ?? ROLE_COLORS[0]!,
      parentId: parentId ?? "",
    }),
  );
  const [teamName, setTeamName] = useState(
    template?.kind === "team"
      ? messages(template.name)
      : initialKind === "team"
        ? gt("New Team")
        : "",
  );
  const [teamDescription, setTeamDescription] = useState(
    template?.kind === "team" ? messages(template.description) : "",
  );
  const [teamColor, setTeamColor] = useState(template?.color ?? ROLE_COLORS[0]!);
  const [members, setMembers] = useState<ReadonlyArray<TeamMemberDraft>>(() =>
    (template?.kind === "team" ? template.roles : [firstRole]).map((role, index) =>
      makeMember(role, index),
    ),
  );
  const [leaderKey, setLeaderKey] = useState(() => members[0]?.key ?? "");
  const [description, setDescription] = useState("");
  const [templateApplied, setTemplateApplied] = useState(template !== null);

  const installedSkills = installedMarketplaceItems(marketplace.items, "skill");
  const installedMcpServers = installedMarketplaceItems(marketplace.items, "mcp");
  const installedIntegrations = installedMarketplaceItems(marketplace.items, "integration");

  const stepIndex = STEPS.findIndex((entry) => entry.id === step);

  const update = (patch: Partial<AgentDraft>) => setDraft((current) => ({ ...current, ...patch }));

  const toggleKind = (next: CreateKind) => {
    setKind(next);
    if (next === "team" && teamName.trim().length === 0) {
      setTeamName(gt("New Team"));
    }
  };

  const applyTeamTemplate = (id: string) => {
    const next = findWorkspaceTemplate(id);
    if (next === null) return;
    setTemplateApplied(true);
    if (next.kind === "team") {
      setKind("team");
      setTeamName(messages(next.name));
      setTeamDescription(messages(next.description));
      setTeamColor(next.color);
      const nextMembers = next.roles.map((role, index) => makeMember(role, index));
      setMembers(nextMembers);
      setLeaderKey(nextMembers[0]?.key ?? "");
    } else {
      setKind("agent");
      const role = next.roles[0] ?? "Project Manager";
      const roleTemplate = templateRole(role);
      update({
        name: messages(next.name),
        role,
        specialization: roleTemplate.specialization,
        instructions: roleTemplate.instructions,
        tools: roleTemplate.tools.join(", "),
        color: next.color,
      });
    }
  };

  const generateDraft = () => {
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

  const toggleSkill = (name: string, checked: boolean) => {
    const current = draft.skills
      .split(",")
      .map((value) => value.trim())
      .filter(Boolean);
    update({
      skills: (checked
        ? [...new Set([...current, name])]
        : current.filter((value) => value !== name)
      ).join(", "),
    });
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

  const toggleMcpTool = (name: string, checked: boolean) => {
    update({
      mcpTools: checked
        ? [...new Set([...draft.mcpTools, name])]
        : draft.mcpTools.filter((tool) => tool !== name),
    });
  };

  const toggleIntegration = (id: string, checked: boolean) => {
    update({
      integrations: checked
        ? [...new Set([...draft.integrations, id])]
        : draft.integrations.filter((integration) => integration !== id),
    });
  };

  const addMember = (role: string) => {
    const member = makeMember(role, members.length);
    setMembers((current) => [...current, member]);
    if (leaderKey.length === 0) setLeaderKey(member.key);
  };

  const removeMember = (key: string) => {
    setMembers((current) => current.filter((member) => member.key !== key));
    if (leaderKey === key) {
      setLeaderKey(members.find((member) => member.key !== key)?.key ?? "");
    }
  };

  const updateMember = (key: string, patch: Partial<TeamMemberDraft>) => {
    setMembers((current) =>
      current.map((member) => (member.key === key ? { ...member, ...patch } : member)),
    );
  };

  const close = () => navigate({ href: "/agents" });

  const save = () => {
    if (kind === "team") {
      const leaderMember = members.find((member) => member.key === leaderKey) ?? members[0];
      if (leaderMember === undefined) return;
      const build = (member: TeamMemberDraft, parent: string | null): WorkspaceAgent =>
        createAgent({
          name: member.name.trim() || member.role,
          role: member.role,
          specialization: member.specialization,
          description: member.specialization,
          instructions: draft.instructions,
          providerInstanceId: draft.providerInstanceId,
          providerLabel: draft.providerLabel,
          model: draft.model,
          harness: draft.harness || "ACP",
          tools: templateRole(member.role).tools,
          skills: draft.skills
            .split(",")
            .map((v) => v.trim())
            .filter(Boolean),
          mcpServers: draft.mcpServers,
          mcpTools: draft.mcpTools,
          integrations: draft.integrations,
          memory: draft.memory,
          executionMode: draft.executionMode,
          maxDelegationDepth: draft.maxDelegationDepth,
          parentId: parent,
          worktree: draft.worktree,
          color: member.color,
        });
      const leader = build(leaderMember, parentId ?? null);
      const others = members
        .filter((member) => member.key !== leaderMember.key)
        .map((member) => build(member, leader.id));
      const group: WorkspaceGroup = {
        id: newId(),
        name: teamName.trim() || gt("New Team"),
        description: teamDescription.trim() || gt("A coordinated team of agents."),
        color: teamColor,
        leaderId: leader.id,
        favorite: false,
        collapsed: false,
      };
      workspace.addTeam({ group, agents: [leader, ...others], leaderId: leader.id });
      selectConversation({ kind: "group", id: group.id });
      close();
      return;
    }

    const agent = buildAgentFromDraft(draft);
    workspace.addAgent(agent);
    selectConversation({ kind: "agent", id: agent.id });
    close();
  };

  const next = () => {
    const index = STEPS.findIndex((entry) => entry.id === step);
    const following = STEPS[index + 1];
    if (following !== undefined) setStep(following.id);
  };

  const previous = () => {
    const index = STEPS.findIndex((entry) => entry.id === step);
    const before = STEPS[index - 1];
    if (before !== undefined) setStep(before.id);
  };

  const canCreate = kind === "team" ? members.length > 0 && teamName.trim().length > 0 : true;

  return (
    <AppRouteModal label={kind === "team" ? gt("New team") : gt("New agent")} onClose={close}>
      <div className="relative flex min-h-0 flex-1">
        <nav className="hidden w-56 shrink-0 flex-col border-e border-border bg-muted/30 p-3 sm:flex">
          <div className="mb-4 flex items-start gap-2.5 border-b border-border/60 px-1 pb-4">
            <span className="mt-0.5 grid size-8 shrink-0 place-items-center rounded-lg border border-border bg-background">
              <UsersIcon className="size-4 text-primary" />
            </span>
            <div className="min-w-0">
              <p className="text-sm font-semibold">
                <T>Agent workspace</T>
              </p>
              <p className="mt-0.5 text-3xs leading-relaxed text-muted-foreground">
                <T>Build one specialist or a coordinated team.</T>
              </p>
            </div>
          </div>
          <div className="flex items-center gap-1 rounded-lg bg-muted/70 p-0.5">
            {(
              [
                ["agent", gt("Single agent")],
                ["team", gt("Team")],
              ] as const
            ).map(([id, label]) => (
              <button
                key={id}
                type="button"
                className={cn(
                  "flex-1 rounded-md px-2 py-1.5 text-3xs font-medium transition-colors",
                  kind === id
                    ? "bg-background text-foreground shadow-sm"
                    : "text-muted-foreground hover:text-foreground",
                )}
                onClick={() => toggleKind(id)}
              >
                {label}
              </button>
            ))}
          </div>
          <ol className="mt-4 space-y-0.5">
            {STEPS.map((entry, index) => {
              const Icon = STEP_ICONS[entry.id];
              const active = entry.id === step;
              const complete = index < stepIndex;
              return (
                <li key={entry.id}>
                  <button
                    type="button"
                    className={cn(
                      "flex w-full items-center gap-2 rounded-lg px-2 py-1.5 text-left text-xs transition-colors",
                      active
                        ? "bg-accent text-foreground"
                        : "text-muted-foreground hover:bg-accent/60 hover:text-foreground",
                    )}
                    onClick={() => setStep(entry.id)}
                  >
                    <span
                      className={cn(
                        "grid size-5 shrink-0 place-items-center rounded-full border text-4xs",
                        active
                          ? "border-primary bg-primary text-primary-foreground"
                          : complete
                            ? "border-primary/40 text-primary"
                            : "border-border",
                      )}
                    >
                      {complete ? <CheckIcon className="size-3" /> : index + 1}
                    </span>
                    <Icon className="size-3.5 shrink-0" />
                    <span className="truncate">{entry.label}</span>
                  </button>
                </li>
              );
            })}
          </ol>
        </nav>

        <div className="flex min-h-0 min-w-0 flex-1 flex-col">
          <header className="flex h-12 shrink-0 items-center gap-3 border-b border-border px-4">
            <div className="min-w-0 flex-1">
              <p className="truncate text-sm font-semibold">
                {kind === "team" ? gt("Create a team") : gt("Create an agent")}
              </p>
              <p className="truncate text-3xs text-muted-foreground">
                {step === "basics"
                  ? gt("Name the workspace and describe its job.")
                  : step === "model"
                    ? gt("Choose the provider, model, and harness.")
                    : step === "skills"
                      ? gt("Equip installed marketplace resources.")
                      : step === "behaviour"
                        ? gt("Set instructions, memory, and autonomy.")
                        : kind === "team"
                          ? gt("Choose the leader and members.")
                          : gt("Place the agent in the org chart.")}
              </p>
            </div>
            <AppRouteModalClose />
          </header>

          <div className="scrollbar-gutter-both min-h-0 flex-1 overflow-y-auto p-4 sm:p-6">
            {step === "basics" ? (
              <div className="mx-auto grid max-w-2xl gap-4">
                {kind === "agent" ? (
                  <div className="rounded-xl border border-border bg-muted/20 p-3">
                    <p className="text-xs font-semibold">
                      <T>Describe the role</T>
                    </p>
                    <p className="mt-1 text-2xs text-muted-foreground">
                      <T>Draft a starting configuration, then edit any field.</T>
                    </p>
                    <Textarea
                      className="mt-2 min-h-20"
                      placeholder={gt(
                        "Example: Own the API layer, design REST contracts, add integration tests, and coordinate with the frontend agent.",
                      )}
                      value={description}
                      onChange={(event) => setDescription(event.target.value)}
                    />
                    <div className="mt-2 flex justify-end">
                      <Button
                        size="sm"
                        variant="outline"
                        disabled={description.trim().length === 0}
                        onClick={generateDraft}
                      >
                        <Wand2Icon className="size-3.5" />
                        {gt("Generate draft")}
                      </Button>
                    </div>
                  </div>
                ) : null}

                {!templateApplied ? (
                  <label className="grid gap-1">
                    <span className="text-3xs font-medium uppercase tracking-widest text-muted-foreground">
                      <T>Start from a template</T>
                    </span>
                    <Select
                      value="custom"
                      onValueChange={(value) => {
                        if (value !== null && value !== "custom") applyTeamTemplate(value);
                      }}
                    >
                      <SelectTrigger size="sm">
                        <SelectValue>{gt("Custom configuration")}</SelectValue>
                      </SelectTrigger>
                      <SelectPopup>
                        <SelectItem value="custom">{gt("Custom configuration")}</SelectItem>
                        <SelectItem value="software-dev">{gt("Software Dev Team")}</SelectItem>
                        <SelectItem value="solo-backend">{gt("Backend Platform Agent")}</SelectItem>
                        <SelectItem value="solo-reviewer">{gt("Quality Reviewer")}</SelectItem>
                      </SelectPopup>
                    </Select>
                  </label>
                ) : null}

                {kind === "team" ? (
                  <div className="grid gap-3 sm:grid-cols-2">
                    <label className="grid gap-1 sm:col-span-2">
                      <span className="text-3xs font-medium uppercase tracking-widest text-muted-foreground">
                        <T>Team name</T>
                      </span>
                      <div className="flex items-center gap-2">
                        <AgentAvatar name={teamName || "Team"} color={teamColor} square />
                        <Input
                          size="sm"
                          value={teamName}
                          placeholder={gt("Product Delivery")}
                          onValueChange={setTeamName}
                        />
                      </div>
                    </label>
                    <label className="grid gap-1 sm:col-span-2">
                      <span className="text-3xs font-medium uppercase tracking-widest text-muted-foreground">
                        <T>Description</T>
                      </span>
                      <Input
                        size="sm"
                        value={teamDescription}
                        placeholder={gt("A software development team")}
                        onValueChange={setTeamDescription}
                      />
                    </label>
                    <ColorField
                      label={gt("Team color")}
                      value={teamColor}
                      onChange={setTeamColor}
                    />
                  </div>
                ) : (
                  <div className="grid gap-3 sm:grid-cols-2">
                    <label className="grid gap-1">
                      <span className="text-3xs font-medium uppercase tracking-widest text-muted-foreground">
                        <T>Name</T>
                      </span>
                      <div className="flex items-center gap-2">
                        <AgentAvatar name={draft.name || "Agent"} color={draft.color} />
                        <Input
                          size="sm"
                          value={draft.name}
                          placeholder={gt("Backend Platform Agent")}
                          onValueChange={(value) => update({ name: value })}
                        />
                      </div>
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
                        <T>Description</T>
                      </span>
                      <Input
                        size="sm"
                        value={draft.description}
                        placeholder={gt("What this agent owns and when to delegate")}
                        onValueChange={(value) => update({ description: value })}
                      />
                    </label>
                    <ColorField
                      label={gt("Agent color")}
                      value={draft.color}
                      onChange={(color) => update({ color })}
                    />
                  </div>
                )}
              </div>
            ) : null}

            {step === "model" ? (
              <div className="mx-auto grid max-w-2xl gap-3 sm:grid-cols-2">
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
                  <Select
                    value={draft.model}
                    onValueChange={(value) => {
                      if (value !== null) update({ model: value });
                    }}
                  >
                    <SelectTrigger size="sm">
                      <SelectValue>{draft.model || gt("Model ID")}</SelectValue>
                    </SelectTrigger>
                    <SelectPopup>
                      {(
                        providerOptions.find((option) => option.id === draft.providerInstanceId)
                          ?.models ?? []
                      ).map((model) => (
                        <SelectItem key={model} value={model}>
                          {model}
                        </SelectItem>
                      ))}
                    </SelectPopup>
                  </Select>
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
            ) : null}

            {step === "skills" ? (
              <div className="mx-auto grid max-w-3xl gap-3 md:grid-cols-3">
                <CapabilityColumn
                  title={gt("Skills")}
                  empty={gt("No installed skills")}
                  items={installedSkills.map((item) => ({
                    id: item.id,
                    label: item.name,
                    checked: draft.skills
                      .split(",")
                      .map((value) => value.trim())
                      .includes(item.name),
                    onChange: (checked) => toggleSkill(item.name, checked),
                  }))}
                />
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
                        <div key={item.id}>
                          <label className="flex items-center gap-2 rounded-md px-1 py-1 text-xs">
                            <Checkbox
                              checked={checked}
                              onCheckedChange={(value) => toggleMcpServer(item, value)}
                            />
                            <span className="min-w-0 flex-1 truncate">{item.name}</span>
                            <span className="text-3xs text-muted-foreground">{tools.length}</span>
                          </label>
                          {checked
                            ? tools.map((tool) => (
                                <label
                                  key={tool.name}
                                  className="ms-6 flex items-center gap-2 rounded-md px-1 py-0.5 text-2xs text-muted-foreground"
                                >
                                  <Checkbox
                                    checked={draft.mcpTools.includes(tool.name)}
                                    onCheckedChange={(value) => toggleMcpTool(tool.name, value)}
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
                <CapabilityColumn
                  title={gt("Integrations")}
                  empty={gt("No connected integrations")}
                  items={installedIntegrations.map((item) => ({
                    id: item.id,
                    label: item.name,
                    checked: draft.integrations.includes(item.id),
                    onChange: (checked) => toggleIntegration(item.id, checked),
                  }))}
                />
              </div>
            ) : null}

            {step === "behaviour" ? (
              <div className="mx-auto grid max-w-2xl gap-3">
                <label className="grid gap-1">
                  <span className="text-3xs font-medium uppercase tracking-widest text-muted-foreground">
                    <T>Instructions</T>
                  </span>
                  <Textarea
                    className="min-h-32"
                    value={draft.instructions}
                    onChange={(event) => update({ instructions: event.target.value })}
                  />
                </label>
                <div className="grid gap-3 sm:grid-cols-3">
                  <label className="grid gap-1">
                    <span className="text-3xs font-medium uppercase tracking-widest text-muted-foreground">
                      <T>Memory</T>
                    </span>
                    <Select
                      value={draft.memory}
                      onValueChange={(value) => {
                        if (value !== null) {
                          update({ memory: value as WorkspaceAgent["memory"] });
                        }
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
                          update({
                            executionMode: value as WorkspaceAgent["executionMode"],
                          });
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
                      <T>Delegation depth</T>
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
                </div>
              </div>
            ) : null}

            {step === "team" ? (
              <div className="mx-auto grid max-w-2xl gap-3">
                {kind === "team" ? (
                  <>
                    <p className="text-2xs text-muted-foreground">
                      <T>
                        Pick a leader, then add the specialists that work under them. Every member
                        shares the model, skills, and behaviour from the previous steps.
                      </T>
                    </p>
                    <div className="space-y-2">
                      {members.map((member) => (
                        <div
                          key={member.key}
                          className="grid gap-2 rounded-xl border border-border bg-card/50 p-2.5 sm:grid-cols-[auto_1fr_1fr_auto] sm:items-center"
                        >
                          <AgentAvatar name={member.name} color={member.color} />
                          <Input
                            size="sm"
                            value={member.name}
                            aria-label={gt("Member name")}
                            onValueChange={(value) => updateMember(member.key, { name: value })}
                          />
                          <Select
                            value={member.role}
                            onValueChange={(value) => {
                              if (value !== null) {
                                const template = templateRole(value);
                                updateMember(member.key, {
                                  role: value,
                                  specialization: template.specialization,
                                });
                              }
                            }}
                          >
                            <SelectTrigger size="sm">
                              <SelectValue>{member.role}</SelectValue>
                            </SelectTrigger>
                            <SelectPopup>
                              {roleTemplates.map((role) => (
                                <SelectItem key={role.role} value={role.role}>
                                  {role.role}
                                </SelectItem>
                              ))}
                            </SelectPopup>
                          </Select>
                          <div className="flex items-center gap-1">
                            <label className="flex items-center gap-1 text-3xs text-muted-foreground">
                              <input
                                type="radio"
                                name="team-leader"
                                className="accent-primary"
                                checked={leaderKey === member.key}
                                onChange={() => setLeaderKey(member.key)}
                              />
                              <T>Leader</T>
                            </label>
                            <Button
                              aria-label={gt("Remove member")}
                              size="icon-sm"
                              variant="ghost"
                              disabled={members.length <= 1}
                              onClick={() => removeMember(member.key)}
                            >
                              ×
                            </Button>
                          </div>
                        </div>
                      ))}
                    </div>
                    <div className="flex flex-wrap items-center gap-1.5">
                      <span className="text-3xs text-muted-foreground">
                        <T>Add member</T>
                      </span>
                      {roleTemplates.slice(0, 6).map((role) => (
                        <Button
                          key={role.role}
                          size="micro"
                          variant="outline"
                          onClick={() => addMember(role.role)}
                        >
                          + {role.role.replace(/\s*Agent$/, "")}
                        </Button>
                      ))}
                    </div>
                  </>
                ) : (
                  <div className="rounded-xl border border-border bg-muted/20 p-3">
                    <p className="text-xs font-semibold">
                      <T>Standalone agent</T>
                    </p>
                    <p className="mt-1 text-2xs text-muted-foreground">
                      <T>
                        This agent is not part of a team. Set a parent to nest it under another
                        agent, or leave it at the root.
                      </T>
                    </p>
                    <label className="mt-3 grid gap-1">
                      <span className="text-3xs font-medium uppercase tracking-widest text-muted-foreground">
                        <T>Parent</T>
                      </span>
                      <Select
                        value={draft.parentId || "root"}
                        onValueChange={(value) =>
                          update({ parentId: value === null || value === "root" ? "" : value })
                        }
                      >
                        <SelectTrigger size="sm">
                          <SelectValue>
                            {draft.parentId
                              ? (workspace.state.agents.find((agent) => agent.id === draft.parentId)
                                  ?.name ?? gt("Parent agent"))
                              : gt("Root agent")}
                          </SelectValue>
                        </SelectTrigger>
                        <SelectPopup>
                          <SelectItem value="root">{gt("Root agent")}</SelectItem>
                          {workspace.state.agents.map((agent) => (
                            <SelectItem key={agent.id} value={agent.id}>
                              {agent.name}
                            </SelectItem>
                          ))}
                        </SelectPopup>
                      </Select>
                    </label>
                  </div>
                )}
                <div className="rounded-xl border border-border bg-muted/20 p-3">
                  <p className="text-xs font-semibold">
                    <T>Summary</T>
                  </p>
                  <p className="mt-1 text-2xs text-muted-foreground">
                    {kind === "team"
                      ? gt("{count} members, led by {leader}.", {
                          count: members.length,
                          leader:
                            members.find((member) => member.key === leaderKey)?.name ??
                            gt("the first member"),
                        })
                      : gt("{name} will be created as a standalone agent.", {
                          name: draft.name || gt("New Agent"),
                        })}
                  </p>
                </div>
              </div>
            ) : null}
          </div>

          <footer className="flex h-14 shrink-0 items-center gap-2 border-t border-border px-4">
            <Button size="sm" variant="ghost-muted" disabled={stepIndex === 0} onClick={previous}>
              <ArrowLeftIcon className="size-3.5" />
              {gt("Back")}
            </Button>
            <span className="ms-auto text-3xs text-muted-foreground">
              {gt("Step {current} of {total}", {
                current: stepIndex + 1,
                total: STEPS.length,
              })}
            </span>
            {stepIndex < STEPS.length - 1 ? (
              <Button size="sm" variant="outline" onClick={next}>
                {gt("Next")}
                <ArrowRightIcon className="size-3.5" />
              </Button>
            ) : null}
            <Button size="sm" disabled={!canCreate} onClick={save}>
              <CheckIcon className="size-3.5" />
              {kind === "team" ? gt("Create team") : gt("Create agent")}
            </Button>
          </footer>
        </div>
      </div>
    </AppRouteModal>
  );
}

function ColorField({
  label,
  value,
  onChange,
}: {
  label: string;
  value: string;
  onChange: (color: string) => void;
}) {
  return (
    <div className="grid gap-1 sm:col-span-2">
      <span className="text-3xs font-medium uppercase tracking-widest text-muted-foreground">
        {label}
      </span>
      <div className="flex flex-wrap items-center gap-1.5">
        {ROLE_COLORS.map((color) => (
          <button
            key={color}
            type="button"
            aria-label={color}
            aria-pressed={value === color}
            className={cn(
              "size-6 rounded-full border-2 transition-transform",
              value === color ? "scale-110 border-foreground" : "border-transparent",
            )}
            style={{ backgroundColor: color }}
            onClick={() => onChange(color)}
          />
        ))}
      </div>
    </div>
  );
}

function CapabilityColumn({
  title,
  empty,
  items,
}: {
  title: string;
  empty: string;
  items: ReadonlyArray<{
    id: string;
    label: string;
    checked: boolean;
    onChange: (checked: boolean) => void;
  }>;
}) {
  return (
    <div className="min-w-0 space-y-1">
      <p className="text-3xs font-medium uppercase tracking-widest text-muted-foreground">
        {title}
      </p>
      {items.length === 0 ? (
        <p className="text-2xs text-muted-foreground">{empty}</p>
      ) : (
        items.map((item) => (
          <label key={item.id} className="flex items-center gap-2 rounded-md px-1 py-1 text-xs">
            <Checkbox checked={item.checked} onCheckedChange={item.onChange} />
            <span className="truncate">{item.label}</span>
          </label>
        ))
      )}
    </div>
  );
}

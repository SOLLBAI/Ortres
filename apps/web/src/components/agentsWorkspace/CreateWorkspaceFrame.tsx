import type { MarketplaceItem } from "@t3tools/contracts";
import { T, useGT, useMessages } from "gt-react";
import {
  ArrowLeftIcon,
  AlertTriangleIcon,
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
import { useEffect, useRef, useState, type ReactNode } from "react";

import { cn } from "~/lib/utils";
import { AppRouteModal, AppRouteModalClose } from "../AppRouteModal";
import { useCloseAppModal } from "../sidebar/mainAppLocation";
import { Button } from "../ui/button";
import { Input } from "../ui/input";
import { Select, SelectItem, SelectPopup, SelectTrigger, SelectValue } from "../ui/select";
import { Textarea } from "../ui/textarea";
import { installedMarketplaceItems } from "../marketplace/marketplace.logic";
import {
  adoptDefaultProvider,
  agentDraftFromAgent,
  agentDraftIssues,
  agentDraftIssueStep,
  agentPatchFromDraft,
  buildAgentFromDraft,
  initialAgentDraft,
  providerSwitchPatch,
  type AgentDraft,
  type AgentDraftIssue,
} from "./agentForm";
import { reasoningEffortDescriptor } from "./agentEffort";
import { canChangeAgentModel } from "./agentModelLock";
import { AvatarPicker } from "./AvatarPicker";
import { runtimeModeConfig } from "../chat/runtimeModeConfig";
import { runtimeModeForExecutionMode } from "./executionMode";
import {
  capabilityEntries,
  enabledMcpTools,
  isToolOfServer,
  mcpToolKey,
  parseMcpToolKey,
  type CapabilityEntry,
} from "./capabilitySelection";
import { CapabilityRow } from "./CapabilityRow";
import { useAgentsWorkspaceContext } from "./AgentsWorkspaceContext";
import { agentFooterState } from "./agentFooter";
import { visibleWorkspaceState } from "./teamDeletion";
import { ModelPicker } from "./ModelPicker";
import { AgentAvatar } from "./WorkspaceChrome";
import { CreateTeamForm } from "./CreateTeamForm";
import { ROLE_COLORS, type WorkspaceAgent } from "./types";
import { draftAgentFromDescription, executionModeOptions, roleTemplates } from "./workspaceData";
import { findWorkspaceTemplate } from "./workspaceTemplates";

type CreateKind = "agent" | "team";
type StepId = "basics" | "model" | "skills" | "behaviour" | "team";

const STEPS: ReadonlyArray<{ id: StepId; label: ReactNode }> = [
  { id: "basics", label: <T>Basics</T> },
  { id: "model", label: <T>Model & harness</T> },
  { id: "skills", label: <T>Skills & MCP</T> },
  { id: "behaviour", label: <T>Behaviour</T> },
  { id: "team", label: <T>Placement</T> },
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

export function CreateWorkspaceFrame({
  initialType,
  templateId,
  parentId,
  groupId,
  agentId,
}: {
  initialType: CreateKind | undefined;
  templateId: string | undefined;
  parentId: string | undefined;
  /** Set when a team's menu opened the form: the new agent joins that team. */
  groupId?: string | undefined;
  agentId?: string | undefined;
}) {
  const gt = useGT();
  const messages = useMessages();
  const { workspace, project, providerOptions, providers, marketplace, selectConversation } =
    useAgentsWorkspaceContext();
  const visibleState = visibleWorkspaceState(workspace.state);
  const editingAgent =
    agentId === undefined
      ? null
      : (workspace.state.agents.find((agent) => agent.id === agentId) ?? null);
  const template = findWorkspaceTemplate(templateId);
  /** The team this form places the agent in: the menu's team, or the edited agent's team. */
  const placementGroup =
    groupId !== undefined
      ? (visibleState.groups.find((group) => group.id === groupId) ?? null)
      : editingAgent?.groupId != null
        ? (visibleState.groups.find((group) => group.id === editingAgent.groupId) ?? null)
        : null;
  const isTeamPlacement = placementGroup !== null;
  /** Parent options stay inside the agent's own world, so team members do not repeat by name. */
  const parentCandidates = visibleState.agents.filter(
    (candidate) =>
      candidate.id !== editingAgent?.id &&
      (placementGroup === null
        ? candidate.groupId === null
        : candidate.groupId === placementGroup.id),
  );
  const initialKind: CreateKind =
    agentId !== undefined ? "agent" : (initialType ?? template?.kind ?? "agent");
  const firstRole = template?.roles[0] ?? "";
  const firstTemplate = template === null ? null : templateRole(firstRole);
  // The entry point decides the kind: "New agent" opens only the agent form, "New team" only the team form.
  const kind = initialKind;
  const [step, setStep] = useState<StepId>("basics");
  const [nameTouched, setNameTouched] = useState(false);
  const [triedNext, setTriedNext] = useState(false);
  const formRef = useRef<HTMLDivElement>(null);
  const [draft, setDraft] = useState<AgentDraft>(() =>
    editingAgent !== null
      ? agentDraftFromAgent(editingAgent)
      : initialAgentDraft(providerOptions[0], {
          name: template?.kind === "agent" ? messages(template.name) : "",
          role: firstRole,
          specialization: firstTemplate?.specialization ?? "",
          instructions: firstTemplate?.instructions ?? "",
          tools: firstTemplate?.tools.join(", ") ?? "",
          color: template?.color ?? ROLE_COLORS[0]!,
          parentId: parentId ?? placementGroup?.deputyId ?? placementGroup?.leaderId ?? "",
        }),
  );
  const [description, setDescription] = useState("");
  const [templateApplied, setTemplateApplied] = useState(
    template !== null || editingAgent !== null,
  );
  const [submitting, setSubmitting] = useState(false);
  const [saveError, setSaveError] = useState<string | null>(null);
  const leaving = useRef(false);
  const saving = useRef(false);

  /* oxlint-disable t3code/no-unreasoned-state-sync, react/set-state-in-effect -- Providers finish loading after the form mounts; adopt the first one when the draft has none. */
  useEffect(() => {
    setDraft((current) => adoptDefaultProvider(current, providerOptions));
  }, [providerOptions]);
  /* oxlint-enable t3code/no-unreasoned-state-sync, react/set-state-in-effect */

  const scope = { projectId: project.id, agentId: editingAgent?.id ?? null };
  const installedSkills = installedMarketplaceItems(marketplace.items, "skill", scope);
  const installedMcpServers = installedMarketplaceItems(marketplace.items, "mcp", scope);
  const installedIntegrations = installedMarketplaceItems(marketplace.items, "integration", scope);

  const skillEntries = capabilityEntries(
    installedSkills.map((item) => ({ id: item.name, label: item.name })),
    draft.skills
      .split(",")
      .map((value) => value.trim())
      .filter(Boolean),
  );
  const mcpServerEntries = capabilityEntries(
    installedMcpServers.map((item) => ({ id: item.id, label: item.name })),
    draft.mcpServers,
  );
  const integrationEntries = capabilityEntries(
    installedIntegrations.map((item) => ({ id: item.id, label: item.name })),
    draft.integrations,
  );
  // Tool assignments whose server is no longer assigned (or no longer parses) still need a way out.
  const orphanToolEntries = capabilityEntries(
    [],
    draft.mcpTools.filter((key) => {
      const parts = parseMcpToolKey(key);
      return parts === null || !draft.mcpServers.includes(parts.serverId);
    }),
  );

  const stepIndex = STEPS.findIndex((entry) => entry.id === step);
  const footerState = agentFooterState(stepIndex, STEPS.length);

  const update = (patch: Partial<AgentDraft>) => setDraft((current) => ({ ...current, ...patch }));
  const validationIssues = agentDraftIssues(draft, providerOptions);
  // Create and edit share the same rules: a save always has a name, provider and model.
  const issues = validationIssues;
  const stepIssues = (id: StepId): ReadonlyArray<AgentDraftIssue> =>
    issues.filter((issue) => agentDraftIssueStep(issue) === id);
  // No red field on open: the name error waits for a blur or an attempt to leave Basics.
  const showNameError = issues.includes("name") && (nameTouched || triedNext);
  const selectedProvider = providerOptions.find((option) => option.id === draft.providerInstanceId);
  const providerHasNoModels =
    selectedProvider !== undefined && selectedProvider.models.length === 0;
  const providerLocked =
    editingAgent !== null && !canChangeAgentModel(editingAgent, visibleState.tasks);
  const effortDescriptor = reasoningEffortDescriptor(
    providers,
    draft.providerInstanceId,
    draft.model,
  );
  const canSave = issues.length === 0 && !submitting;

  const issueStepLabel = (issue: AgentDraftIssue) =>
    issue === "name"
      ? gt("Name is missing (Basics)")
      : issue === "provider"
        ? gt("Choose a provider (Model & harness)")
        : gt("Choose a model (Model & harness)");

  const focusField = (field: "name" | "provider" | "model") => {
    requestAnimationFrame(() => {
      const target = formRef.current?.querySelector<HTMLElement>(
        `[data-agent-field="${field}"] input, [data-agent-field="${field}"] button`,
      );
      target?.focus();
    });
  };

  const focusIssue = (issue: AgentDraftIssue) => {
    focusField(issue === "name" ? "name" : issue === "provider" ? "provider" : "model");
  };

  const goToStep = (target: StepId) => {
    const targetIndex = STEPS.findIndex((entry) => entry.id === target);
    if (targetIndex <= stepIndex) {
      setStep(target);
      setTriedNext(false);
      return;
    }
    for (let index = stepIndex; index < targetIndex; index += 1) {
      const blocked = stepIssues(STEPS[index]!.id);
      if (blocked.length > 0) {
        setStep(STEPS[index]!.id);
        setTriedNext(true);
        focusIssue(blocked[0]!);
        return;
      }
    }
    setStep(target);
    setTriedNext(false);
  };

  const applyAgentTemplate = (id: string) => {
    const next = findWorkspaceTemplate(id);
    if (next === null || next.kind !== "agent") return;
    setTemplateApplied(true);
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
    const serverTools = enabledMcpTools(item).map((tool) => mcpToolKey(item.id, tool.name));
    update({
      mcpServers: checked
        ? [...new Set([...draft.mcpServers, item.id])]
        : draft.mcpServers.filter((id) => id !== item.id),
      mcpTools: checked
        ? [...new Set([...draft.mcpTools, ...serverTools])]
        : draft.mcpTools.filter((key) => !isToolOfServer(key, item.id)),
    });
  };

  const toggleMcpServerId = (id: string, checked: boolean) => {
    update({
      mcpServers: checked
        ? [...new Set([...draft.mcpServers, id])]
        : draft.mcpServers.filter((serverId) => serverId !== id),
    });
  };

  const toggleMcpTool = (key: string, checked: boolean) => {
    update({
      mcpTools: checked
        ? [...new Set([...draft.mcpTools, key])]
        : draft.mcpTools.filter((tool) => tool !== key),
    });
  };

  const toggleIntegration = (id: string, checked: boolean) => {
    update({
      integrations: checked
        ? [...new Set([...draft.integrations, id])]
        : draft.integrations.filter((integration) => integration !== id),
    });
  };

  // The create frame is an app modal: closing steps back to the Agents page behind it, so its
  // conversation, tab and scroll state survive instead of remounting from a fresh navigation.
  const closeAppModal = useCloseAppModal("/agents");
  const close = () => {
    leaving.current = true;
    closeAppModal();
  };

  const save = async () => {
    if (saving.current || !canSave) return;
    saving.current = true;
    setSubmitting(true);
    setSaveError(null);
    let agent: WorkspaceAgent | null = null;
    try {
      if (editingAgent !== null) {
        workspace.updateAgent(editingAgent.id, agentPatchFromDraft(draft));
        const result = await workspace.saveNow();
        if (leaving.current) return;
        if (!result.ok) {
          saving.current = false;
          setSubmitting(false);
          setSaveError(result.message ?? gt("The agent could not be saved. Try again."));
          return;
        }
        saving.current = false;
        setSubmitting(false);
        selectConversation({ kind: "agent", id: editingAgent.id });
        return;
      }
      agent = buildAgentFromDraft(draft);
      // Opened from a team's menu: the agent joins that team, not the standalone canvas.
      if (placementGroup !== null) {
        agent = { ...agent, groupId: placementGroup.id, executionModeSource: "team" };
      }
      const result = await workspace.addAgent(agent);
      if (leaving.current) return;
      if (!result.ok) {
        workspace.removeAgents([agent.id]);
        saving.current = false;
        setSubmitting(false);
        setSaveError(result.message ?? gt("The agent could not be saved. Try again."));
        return;
      }
      saving.current = false;
      setSubmitting(false);
      // Selecting the chat leaves /agents/new and closes the modal.
      selectConversation({ kind: "agent", id: agent.id });
    } catch {
      if (leaving.current) return;
      if (agent !== null) workspace.removeAgents([agent.id]);
      saving.current = false;
      setSubmitting(false);
      setSaveError(gt("The agent could not be saved. Try again."));
    }
  };

  const next = () => {
    const current = stepIssues(step);
    if (current.length > 0) {
      setTriedNext(true);
      focusIssue(current[0]!);
      return;
    }
    setTriedNext(false);
    const index = STEPS.findIndex((entry) => entry.id === step);
    const following = STEPS[index + 1];
    if (following !== undefined) setStep(following.id);
  };

  const previous = () => {
    const index = STEPS.findIndex((entry) => entry.id === step);
    const before = STEPS[index - 1];
    if (before !== undefined) setStep(before.id);
  };

  return (
    <AppRouteModal
      label={
        editingAgent !== null
          ? gt("Edit agent")
          : kind === "team"
            ? gt("New team")
            : gt("New agent")
      }
      onClose={close}
      // A clearer frame so the window stands out from the dark app behind it.
      className="sm:border-foreground/25 sm:ring-1 sm:ring-foreground/10"
    >
      <div className="relative flex min-h-0 flex-1">
        <nav className="hidden w-56 shrink-0 flex-col border-e border-foreground/15 bg-muted/30 p-3 sm:flex">
          <div className="mb-4 flex items-start gap-2.5 border-b border-border/60 px-1 pb-4">
            <span className="mt-0.5 grid size-8 shrink-0 place-items-center rounded-lg border border-border bg-background">
              {kind === "team" ? (
                <UsersIcon className="size-4 text-primary" />
              ) : (
                <BotIcon className="size-4 text-primary" />
              )}
            </span>
            <div className="min-w-0">
              <p className="text-sm font-semibold">
                {editingAgent !== null ? (
                  <T>Edit agent</T>
                ) : kind === "team" ? (
                  <T>New team</T>
                ) : (
                  <T>New agent</T>
                )}
              </p>
              <p className="mt-0.5 text-3xs leading-relaxed text-muted-foreground">
                {editingAgent !== null ? (
                  <T>Update this specialist's settings.</T>
                ) : kind === "team" ? (
                  <T>You lead the team; one AI manager coordinates the members.</T>
                ) : (
                  <T>One specialist, set up step by step.</T>
                )}
              </p>
            </div>
          </div>
          {kind === "team" ? (
            <ul className="mt-4 space-y-2 px-1 text-3xs leading-relaxed text-muted-foreground">
              <li>
                <T>Pick agents you already have, or add a harness with just a name.</T>
              </li>
              <li>
                <T>One AI member is your manager: it receives team messages and delegates.</T>
              </li>
              <li>
                <T>Roles, skills and MCP servers can be set later.</T>
              </li>
            </ul>
          ) : (
            <ol className="mt-4 space-y-0.5">
              {STEPS.map((entry, index) => {
                const Icon = STEP_ICONS[entry.id];
                const active = entry.id === step;
                const invalid = stepIssues(entry.id).length > 0;
                const complete = index < stepIndex && !invalid;
                return (
                  <li key={entry.id}>
                    <button
                      type="button"
                      aria-current={active ? "step" : undefined}
                      className={cn(
                        "flex w-full items-center gap-2 rounded-lg px-2 py-1.5 text-left text-xs transition-colors",
                        active
                          ? "bg-accent text-foreground"
                          : "text-muted-foreground hover:bg-accent/60 hover:text-foreground",
                      )}
                      onClick={() => goToStep(entry.id)}
                    >
                      <span
                        className={cn(
                          "grid size-5 shrink-0 place-items-center rounded-full border text-4xs",
                          active
                            ? "border-primary bg-primary text-primary-foreground"
                            : invalid
                              ? "border-destructive/60 text-destructive"
                              : complete
                                ? "border-primary/40 text-primary"
                                : "border-border",
                        )}
                      >
                        {invalid ? (
                          <AlertTriangleIcon className="size-3" />
                        ) : complete ? (
                          <CheckIcon className="size-3" />
                        ) : (
                          index + 1
                        )}
                      </span>
                      <Icon className="size-3.5 shrink-0" />
                      <span className="truncate">{entry.label}</span>
                    </button>
                  </li>
                );
              })}
            </ol>
          )}
        </nav>

        {kind === "team" ? (
          <CreateTeamForm
            agents={visibleState.agents}
            teams={visibleState.groups}
            providerOptions={providerOptions}
            marketplaceItems={marketplace.items}
            projectId={project.id}
            parentId={parentId ?? null}
            initialName={template?.kind === "team" ? messages(template.name) : ""}
            initialDescription={template?.kind === "team" ? messages(template.description) : ""}
            initialColor={template?.color ?? ROLE_COLORS[0]!}
            initialRoles={template?.kind === "team" ? template.roles : []}
            onCancel={close}
            onCreate={({ group, agents }) => {
              workspace.addTeam({ group, agents, leaderId: group.leaderId ?? agents[0]!.id });
              // The group selection opens the team; closing afterwards would drop it.
              selectConversation({ kind: "group", id: group.id });
            }}
          />
        ) : (
          <div className="flex min-h-0 min-w-0 flex-1 flex-col">
            <header className="flex h-12 shrink-0 items-center gap-3 border-b border-border px-4">
              <div className="min-w-0 flex-1">
                <p className="truncate text-sm font-semibold">
                  {editingAgent !== null ? gt("Edit agent") : gt("Create an agent")}
                </p>
                <p className="truncate text-3xs text-muted-foreground">
                  {step === "basics"
                    ? gt("Name the workspace and describe its job.")
                    : step === "model"
                      ? gt("Choose the provider, model, and harness.")
                      : step === "skills"
                        ? gt("Equip installed marketplace resources.")
                        : step === "behaviour"
                          ? gt("Set instructions and autonomy.")
                          : gt("Place the agent in the org chart.")}
                </p>
              </div>
              <AppRouteModalClose />
            </header>

            <div
              ref={formRef}
              className="scrollbar-gutter-both min-h-0 flex-1 overflow-y-auto p-4 sm:p-6"
            >
              {step === "basics" ? (
                <div className="mx-auto grid max-w-2xl gap-4">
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

                  {!templateApplied ? (
                    <label className="grid gap-1">
                      <span className="text-3xs font-medium uppercase tracking-widest text-muted-foreground">
                        <T>Start from a template</T>
                      </span>
                      <Select
                        value="custom"
                        onValueChange={(value) => {
                          if (value !== null && value !== "custom") applyAgentTemplate(value);
                        }}
                      >
                        <SelectTrigger size="sm">
                          <SelectValue>{gt("Custom configuration")}</SelectValue>
                        </SelectTrigger>
                        <SelectPopup>
                          <SelectItem value="custom">{gt("Custom configuration")}</SelectItem>
                          <SelectItem value="solo-backend">
                            {gt("Backend Platform Agent")}
                          </SelectItem>
                          <SelectItem value="solo-reviewer">{gt("Quality Reviewer")}</SelectItem>
                        </SelectPopup>
                      </Select>
                    </label>
                  ) : null}

                  <div className="grid gap-3 sm:grid-cols-2">
                    <label className="grid gap-1" data-agent-field="name">
                      <span className="text-3xs font-medium uppercase tracking-widest text-muted-foreground">
                        <T>Name</T>
                      </span>
                      <div className="flex items-center gap-2">
                        <AgentAvatar name={draft.name || "Agent"} color={draft.color} />
                        <Input
                          size="sm"
                          value={draft.name}
                          aria-label={gt("Name")}
                          placeholder={gt("Backend Platform Agent")}
                          aria-invalid={showNameError ? true : undefined}
                          onValueChange={(value) => update({ name: value })}
                          onBlur={() => setNameTouched(true)}
                        />
                      </div>
                      {showNameError ? (
                        <span className="text-2xs text-destructive">
                          {gt("Give the agent a name.")}
                        </span>
                      ) : null}
                    </label>
                    <label className="grid gap-1">
                      <span className="text-3xs font-medium uppercase tracking-widest text-muted-foreground">
                        <T>Job title (optional)</T>
                      </span>
                      <Input
                        size="sm"
                        value={draft.role}
                        aria-label={gt("Job title (optional)")}
                        placeholder={gt("e.g. Backend developer, Code reviewer, Content writer")}
                        onValueChange={(value) => update({ role: value })}
                      />
                      <span className="text-2xs leading-relaxed text-muted-foreground">
                        <T>
                          Shown under the name and given to the agent as "You are @Name, Backend
                          developer". The team position (Manager / Member) is set in the team, not
                          here.
                        </T>
                      </span>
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
                    <div className="grid gap-1 sm:col-span-2">
                      <span className="text-3xs font-medium uppercase tracking-widest text-muted-foreground">
                        <T>Avatar</T>
                      </span>
                      <AvatarPicker
                        name={draft.name || "Agent"}
                        color={draft.color}
                        value={draft.avatar}
                        onChange={(avatar) => update({ avatar })}
                      />
                    </div>
                    <ColorField
                      label={gt("Agent color")}
                      value={draft.color}
                      onChange={(color) => update({ color })}
                    />
                  </div>
                </div>
              ) : null}

              {step === "model" ? (
                <div className="mx-auto grid max-w-2xl gap-3 sm:grid-cols-2">
                  <label className="grid gap-1" data-agent-field="provider">
                    <span className="text-3xs font-medium uppercase tracking-widest text-muted-foreground">
                      <T>Provider</T>
                    </span>
                    <Select
                      value={draft.providerInstanceId}
                      disabled={providerLocked}
                      onValueChange={(value) => {
                        if (value === null) return;
                        const patch = providerSwitchPatch(draft, value, providerOptions);
                        if (patch !== null) update(patch);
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
                    {providerLocked ? (
                      <span className="text-2xs text-muted-foreground">
                        <T>The provider can be changed when the agent is idle.</T>
                      </span>
                    ) : null}
                    {triedNext && issues.includes("provider") ? (
                      <span className="text-2xs text-destructive">
                        {providerOptions.length === 0
                          ? gt("No provider is connected.")
                          : gt("Choose a provider.")}
                      </span>
                    ) : null}
                  </label>
                  <label className="grid gap-1" data-agent-field="model">
                    <span className="text-3xs font-medium uppercase tracking-widest text-muted-foreground">
                      <T>Model</T>
                    </span>
                    <ModelPicker
                      models={
                        providerOptions.find((option) => option.id === draft.providerInstanceId)
                          ?.models ?? []
                      }
                      value={draft.model}
                      placeholder={gt("Choose a model.")}
                      disabled={providerLocked}
                      onChange={(model) => update({ model })}
                    />
                    {triedNext && issues.includes("model") ? (
                      <span className="text-2xs text-destructive">
                        {providerHasNoModels
                          ? gt("This provider has no models. Connect it in Settings.")
                          : gt("Choose a model.")}
                      </span>
                    ) : null}
                  </label>
                  {effortDescriptor === null ? null : (
                    <label className="grid gap-1">
                      <span className="text-3xs font-medium uppercase tracking-widest text-muted-foreground">
                        <T>Reasoning effort</T>
                      </span>
                      <Select
                        value={
                          draft.effort ||
                          effortDescriptor.currentValue ||
                          effortDescriptor.options.find((option) => option.isDefault)?.id ||
                          ""
                        }
                        onValueChange={(value) => {
                          if (value !== null) update({ effort: value });
                        }}
                      >
                        <SelectTrigger size="sm">
                          <SelectValue placeholder={gt("Choose effort")}>
                            {effortDescriptor.options.find(
                              (option) =>
                                option.id ===
                                (draft.effort ||
                                  effortDescriptor.currentValue ||
                                  effortDescriptor.options.find((candidate) => candidate.isDefault)
                                    ?.id),
                            )?.label ?? gt("Choose effort")}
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
                    </label>
                  )}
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
                marketplace.error !== null ? (
                  <div className="mx-auto max-w-3xl rounded-lg border border-destructive/40 bg-destructive/5 p-3">
                    <p role="alert" className="text-xs text-destructive">
                      {marketplace.error}
                    </p>
                    <Button
                      size="sm"
                      variant="outline"
                      className="mt-2"
                      onClick={() => marketplace.refresh()}
                    >
                      <T>Retry</T>
                    </Button>
                  </div>
                ) : marketplace.loading ? (
                  <p className="mx-auto max-w-3xl text-xs text-muted-foreground">
                    <T>Loading installed resources…</T>
                  </p>
                ) : (
                  <div className="mx-auto grid max-w-3xl gap-3 md:grid-cols-3">
                    <CapabilityColumn
                      title={gt("Skills")}
                      empty={gt("No installed skills")}
                      items={skillEntries.map((entry) => ({
                        ...entry,
                        onChange: (checked) => toggleSkill(entry.id, checked),
                      }))}
                    />
                    <div className="min-w-0 space-y-1">
                      <p className="text-3xs font-medium uppercase tracking-widest text-muted-foreground">
                        <T>MCP servers</T>
                      </p>
                      {mcpServerEntries.length === 0 && orphanToolEntries.length === 0 ? (
                        <div className="space-y-1">
                          <p className="text-2xs text-muted-foreground">
                            <T>No installed MCP servers</T>
                          </p>
                          <MarketplaceLink />
                        </div>
                      ) : (
                        mcpServerEntries.map((entry) => {
                          const item = installedMcpServers.find(
                            (candidate) => candidate.id === entry.id,
                          );
                          const tools =
                            item === undefined
                              ? []
                              : capabilityEntries(
                                  enabledMcpTools(item).map((tool) => ({
                                    id: mcpToolKey(item.id, tool.name),
                                    label: tool.name,
                                  })),
                                  draft.mcpTools.filter((key) => isToolOfServer(key, item.id)),
                                );
                          return (
                            <div key={entry.id}>
                              <CapabilityRow
                                entry={entry}
                                onChange={(checked) =>
                                  item === undefined
                                    ? toggleMcpServerId(entry.id, checked)
                                    : toggleMcpServer(item, checked)
                                }
                              />
                              {entry.checked && !entry.unavailable
                                ? tools.map((tool) => (
                                    <div key={tool.id} className="ms-6">
                                      <CapabilityRow
                                        entry={tool}
                                        onChange={(checked) => toggleMcpTool(tool.id, checked)}
                                      />
                                    </div>
                                  ))
                                : null}
                            </div>
                          );
                        })
                      )}
                      {orphanToolEntries.length === 0 ? null : (
                        <div className="pt-1">
                          <p className="text-3xs font-medium uppercase tracking-widest text-muted-foreground">
                            <T>Unavailable tools</T>
                          </p>
                          {orphanToolEntries.map((entry) => (
                            <CapabilityRow
                              key={entry.id}
                              entry={entry}
                              onChange={(checked) => toggleMcpTool(entry.id, checked)}
                            />
                          ))}
                        </div>
                      )}
                    </div>
                    <CapabilityColumn
                      title={gt("Integrations")}
                      empty={gt("No connected integrations")}
                      emptyAction={<MarketplaceLink />}
                      items={integrationEntries.map((entry) => ({
                        ...entry,
                        onChange: (checked) => toggleIntegration(entry.id, checked),
                      }))}
                    />
                  </div>
                )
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
                  <div className="grid gap-3 sm:grid-cols-2">
                    <label className="grid gap-1">
                      <span className="text-3xs font-medium uppercase tracking-widest text-muted-foreground">
                        <T>Access mode</T>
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
                          <SelectValue>
                            {messages(
                              runtimeModeConfig[runtimeModeForExecutionMode(draft.executionMode)]
                                .label,
                            )}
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
                        onValueChange={(value) =>
                          update({ maxDelegationDepth: Number(value) || 0 })
                        }
                      />
                    </label>
                  </div>
                </div>
              ) : null}

              {step === "team" ? (
                <div className="mx-auto grid max-w-2xl gap-3">
                  <div className="rounded-xl border border-border bg-muted/20 p-3">
                    <p className="text-xs font-semibold">
                      {isTeamPlacement ? <T>Team member</T> : <T>Standalone agent</T>}
                    </p>
                    <p className="mt-1 text-2xs text-muted-foreground">
                      {editingAgent !== null ? (
                        <T>
                          This agent belongs to a team. Changing its parent does not remove it from
                          the team.
                        </T>
                      ) : isTeamPlacement ? (
                        gt("This agent joins {team}. Set a parent to nest it under a teammate.", {
                          team: placementGroup.name,
                        })
                      ) : (
                        <T>
                          This agent is not part of a team. Set a parent to nest it under another
                          agent, or leave it at the root.
                        </T>
                      )}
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
                              ? (visibleState.agents.find((agent) => agent.id === draft.parentId)
                                  ?.name ?? gt("Parent agent"))
                              : gt("Root agent")}
                          </SelectValue>
                        </SelectTrigger>
                        <SelectPopup>
                          <SelectItem value="root">{gt("Root agent")}</SelectItem>
                          {parentCandidates.map((agent) => (
                            <SelectItem key={agent.id} value={agent.id}>
                              {agent.name}
                            </SelectItem>
                          ))}
                        </SelectPopup>
                      </Select>
                    </label>
                  </div>
                  <div className="rounded-xl border border-border bg-muted/20 p-3">
                    <p className="text-xs font-semibold">
                      <T>Summary</T>
                    </p>
                    <p className="mt-1 text-2xs text-muted-foreground">
                      {editingAgent !== null
                        ? gt("{name} will be updated.", {
                            name: draft.name || gt("New Agent"),
                          })
                        : isTeamPlacement
                          ? gt("{name} will be added to {team}.", {
                              name: draft.name || gt("New Agent"),
                              team: placementGroup.name,
                            })
                          : gt("{name} will be created as a standalone agent.", {
                              name: draft.name || gt("New Agent"),
                            })}
                    </p>
                  </div>
                </div>
              ) : null}
            </div>

            {saveError !== null ? (
              <div
                role="alert"
                className="shrink-0 border-t border-destructive/40 bg-destructive/10 px-4 py-2 text-2xs text-destructive"
              >
                {saveError}
              </div>
            ) : null}

            {footerState.showSubmit && issues.length > 0 ? (
              <div className="shrink-0 border-t border-border bg-muted/30 px-4 py-2">
                <p className="text-2xs text-muted-foreground">
                  <T>Before you can save:</T>
                </p>
                <div className="mt-1 flex flex-wrap gap-1.5">
                  {issues.map((issue) => (
                    <button
                      key={issue}
                      type="button"
                      className="rounded-md border border-destructive/40 bg-destructive/5 px-2 py-0.5 text-2xs text-destructive hover:bg-destructive/10"
                      onClick={() => {
                        setStep(agentDraftIssueStep(issue));
                        setTriedNext(true);
                        focusIssue(issue);
                      }}
                    >
                      {issueStepLabel(issue)}
                    </button>
                  ))}
                </div>
              </div>
            ) : null}

            <footer className="flex h-14 shrink-0 items-center gap-2 border-t border-border px-4">
              <Button
                size="sm"
                variant="ghost-muted"
                disabled={footerState.isFirstStep}
                onClick={previous}
              >
                <ArrowLeftIcon className="size-3.5" />
                {gt("Back")}
              </Button>
              <span className="ms-auto truncate text-3xs text-muted-foreground">
                {gt("Step {current} of {total}", {
                  current: stepIndex + 1,
                  total: STEPS.length,
                })}
              </span>
              {footerState.showNext ? (
                <Button size="sm" variant="outline" onClick={next}>
                  {gt("Next")}
                  <ArrowRightIcon className="size-3.5" />
                </Button>
              ) : null}
              {footerState.showSubmit ? (
                <>
                  <Button size="sm" variant="ghost-muted" onClick={close}>
                    <T>Cancel</T>
                  </Button>
                  <Button size="sm" disabled={!canSave} onClick={() => void save()}>
                    <CheckIcon className="size-3.5" />
                    {editingAgent !== null
                      ? submitting
                        ? gt("Saving…")
                        : gt("Save changes")
                      : submitting
                        ? gt("Creating…")
                        : gt("Create agent")}
                  </Button>
                </>
              ) : null}
            </footer>
          </div>
        )}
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

function MarketplaceLink() {
  const gt = useGT();
  return (
    <a
      href="/marketplace"
      target="_blank"
      rel="noreferrer"
      className="inline-flex text-2xs font-medium text-primary underline-offset-2 hover:underline"
    >
      {gt("Open Marketplace")}
    </a>
  );
}

function CapabilityColumn({
  title,
  empty,
  emptyAction,
  items,
}: {
  title: string;
  empty: string;
  emptyAction?: ReactNode;
  items: ReadonlyArray<CapabilityEntry & { onChange: (checked: boolean) => void }>;
}) {
  return (
    <div className="min-w-0 space-y-1">
      <p className="text-3xs font-medium uppercase tracking-widest text-muted-foreground">
        {title}
      </p>
      {items.length === 0 ? (
        <div className="space-y-1">
          <p className="text-2xs text-muted-foreground">{empty}</p>
          {emptyAction}
        </div>
      ) : (
        items.map((item) => <CapabilityRow key={item.id} entry={item} onChange={item.onChange} />)
      )}
    </div>
  );
}

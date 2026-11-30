import { Wand2Icon } from "lucide-react";
import { msg, T, useGT } from "gt-react";
import { useState } from "react";

import { Button } from "../ui/button";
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
  onClose,
  onCreate,
  providerOptions,
}: {
  agents: ReadonlyArray<WorkspaceAgent>;
  defaultParentId: string | null;
  onClose: () => void;
  onCreate: (agent: WorkspaceAgent) => void;
  providerOptions: ReadonlyArray<ProviderOption>;
}) {
  const gt = useGT();
  const [mode, setMode] = useState<"ai" | "manual">("ai");
  const [description, setDescription] = useState("");
  const [draft, setDraft] = useState<AgentDraft>(() => initialDraft(providerOptions[0]));

  const update = (patch: Partial<AgentDraft>) => setDraft((current) => ({ ...current, ...patch }));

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

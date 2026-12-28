import { T, useGT } from "gt-react";
import { CheckIcon, PlusIcon } from "lucide-react";
import { useState } from "react";

import { cn } from "~/lib/utils";
import { Button } from "../ui/button";
import { Checkbox } from "../ui/checkbox";
import { Input } from "../ui/input";
import { Select, SelectItem, SelectPopup, SelectTrigger, SelectValue } from "../ui/select";
import { modelAfterProviderSwitch, type ProviderOption } from "./agentForm";
import { ModelPicker } from "./ModelPicker";
import { AgentAvatar } from "./WorkspaceChrome";
import { ProviderModelLabel } from "./ProviderModelLabel";
import {
  newHarnessMember,
  suggestMemberName,
  uniqueMemberName,
  type TeamMemberEntry,
} from "./teamDraft";
import { agentHarnessLabel, modelLabelForSlug } from "./agentModelLabels";
import type { WorkspaceAgent } from "./types";

type MemberSource = "existing" | "harness";

const LABEL_CLASS = "text-xs font-medium text-foreground";

/**
 * Picks team members like adding contacts to a chat group: tick agents you already have, or add a
 * harness with just a name. Used when creating a team and when adding members to one later.
 */
export function TeamMemberPicker({
  agents,
  providerOptions,
  members,
  onChange,
  embedded = false,
  existingOnly = false,
}: {
  agents: ReadonlyArray<WorkspaceAgent>;
  providerOptions: ReadonlyArray<ProviderOption>;
  members: ReadonlyArray<TeamMemberEntry>;
  onChange: (members: ReadonlyArray<TeamMemberEntry>) => void;
  /** Renders without its own section wrapper so it can sit inside an existing section. */
  embedded?: boolean;
  /** Offers only agents that already exist; the caller has its own way to create one. */
  existingOnly?: boolean;
}) {
  const gt = useGT();
  const defaultProvider = providerOptions[0];
  // Only standalone agents can join a team; a member of any team is never offered.
  const standaloneAgents = agents.filter((agent) => agent.groupId === null);
  const [source, setSource] = useState<MemberSource>(
    existingOnly || standaloneAgents.length > 0 ? "existing" : "harness",
  );
  const [query, setQuery] = useState("");
  const [harnessId, setHarnessId] = useState(defaultProvider?.id ?? "");
  const harness = providerOptions.find((option) => option.id === harnessId) ?? defaultProvider;
  const [harnessModel, setHarnessModel] = useState(defaultProvider?.models[0]?.slug ?? "");
  const [harnessName, setHarnessName] = useState("");
  const setMemberList = onChange;

  const pickedAgentIds = new Set(
    members.flatMap((member) => (member.kind === "existing" ? [member.agentId] : [])),
  );
  // Numbering and typed names both stay clear of the names picked so far, so two members can
  // never end up sharing one name.
  const usedNames = members.flatMap((member) =>
    member.kind === "harness"
      ? [member.name]
      : [agents.find((agent) => agent.id === member.agentId)?.name ?? ""],
  );
  const normalizedQuery = query.trim().toLowerCase();
  const visibleAgents = standaloneAgents.filter(
    (agent) =>
      normalizedQuery.length === 0 ||
      [agent.name, agent.role, agent.harness, agent.providerLabel]
        .join(" ")
        .toLowerCase()
        .includes(normalizedQuery),
  );

  const toggleExisting = (agent: WorkspaceAgent, checked: boolean) => {
    if (checked) {
      // Grouped agents never join a team this way, whatever a caller passes in.
      if (agent.groupId !== null) return;
      setMemberList([
        ...members,
        { key: `existing:${agent.id}`, kind: "existing", agentId: agent.id },
      ]);
    } else {
      setMemberList(
        members.filter((member) => !(member.kind === "existing" && member.agentId === agent.id)),
      );
    }
  };

  const addHarnessMember = () => {
    if (harness === undefined) return;
    const typedName = harnessName.trim();
    setMemberList([
      ...members,
      newHarnessMember({
        name:
          typedName.length > 0
            ? uniqueMemberName(typedName, usedNames)
            : suggestMemberName(harness.label, [
                ...usedNames,
                ...agents.map((agent) => agent.name),
              ]),
        providerInstanceId: harness.id,
        providerLabel: harness.label,
        model: harnessModel,
        index: members.length,
      }),
    ]);
    setHarnessName("");
  };

  const Container = embedded ? "div" : "section";
  return (
    <Container className="@container grid gap-2">
      {existingOnly ? null : (
        <div className="flex items-center gap-1 rounded-lg bg-muted/70 p-0.5">
          {(
            [
              ["existing", gt("Add existing agents")],
              ["harness", gt("Add a new agent")],
            ] as const
          ).map(([id, label]) => (
            <button
              key={id}
              type="button"
              className={cn(
                "flex-1 rounded-md px-2 py-1.5 text-3xs font-medium transition-colors",
                source === id
                  ? "bg-background text-foreground shadow-sm"
                  : "text-muted-foreground hover:text-foreground",
              )}
              onClick={() => setSource(id)}
            >
              {label}
            </button>
          ))}
        </div>
      )}

      {source === "existing" ? (
        <div className="rounded-xl border border-border">
          <div className="border-b border-border/60 p-2">
            <Input
              size="sm"
              value={query}
              placeholder={gt("Search agents")}
              onValueChange={setQuery}
            />
          </div>
          <div className="max-h-64 overflow-y-auto p-1">
            {standaloneAgents.length === 0 ? (
              <p className="px-3 py-4 text-center text-2xs text-muted-foreground">
                {existingOnly ? (
                  <T>No agent is free to join. Create a new one below.</T>
                ) : agents.length === 0 ? (
                  <T>You have no agents yet. Add a harness instead.</T>
                ) : (
                  <T>All your agents are already in a team. Add a harness instead.</T>
                )}
              </p>
            ) : visibleAgents.length === 0 ? (
              <p className="px-3 py-4 text-center text-2xs text-muted-foreground">
                <T>No agents match your search.</T>
              </p>
            ) : (
              visibleAgents.map((agent) => {
                const checked = pickedAgentIds.has(agent.id);
                return (
                  <label
                    key={agent.id}
                    className="flex cursor-pointer items-center gap-2.5 rounded-lg px-2 py-1.5 hover:bg-accent/60"
                  >
                    <Checkbox
                      checked={checked}
                      onCheckedChange={(value) => toggleExisting(agent, value === true)}
                    />
                    <AgentAvatar
                      name={agent.name}
                      color={agent.color}
                      avatar={agent.avatar}
                      size="sm"
                    />
                    <span className="min-w-0 flex-1">
                      <span className="block truncate text-xs font-medium">{agent.name}</span>
                      <span className="block truncate text-3xs text-muted-foreground">
                        <ProviderModelLabel
                          provider={providerOptions.find(
                            (option) => option.id === agent.providerInstanceId,
                          )}
                          model={
                            modelLabelForSlug(
                              providerOptions,
                              agent.providerInstanceId,
                              agent.model,
                            ) || agentHarnessLabel(agent)
                          }
                        />
                      </span>
                    </span>
                    {checked ? <CheckIcon className="size-3.5 text-primary" /> : null}
                  </label>
                );
              })
            )}
          </div>
        </div>
      ) : (
        <div className="grid gap-2 rounded-xl border border-border p-3 @md:grid-cols-2">
          <label className="grid gap-1">
            <span className={LABEL_CLASS}>
              <T>Runs on</T>
            </span>
            <Select
              value={harness?.id ?? ""}
              onValueChange={(value) => {
                if (value === null) return;
                const option = providerOptions.find((candidate) => candidate.id === value);
                setHarnessModel(modelAfterProviderSwitch(harness, option, harnessModel));
                setHarnessId(value);
              }}
            >
              <SelectTrigger size="sm">
                <SelectValue>{harness?.label ?? gt("No harness available")}</SelectValue>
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
            <span className={LABEL_CLASS}>
              <T>Model</T>
            </span>
            <ModelPicker
              models={harness?.models ?? []}
              value={harnessModel}
              onChange={setHarnessModel}
            />
          </label>
          <label className="grid gap-1 @md:col-span-2">
            <span className={LABEL_CLASS}>
              <T>Name</T>
            </span>
            <Input
              size="sm"
              value={harnessName}
              placeholder={gt("What the team calls it, e.g. Alex")}
              onValueChange={setHarnessName}
              onKeyDown={(event) => {
                // Enter commits an IME word; it must not add the member yet.
                if (
                  event.key === "Enter" &&
                  !event.nativeEvent.isComposing &&
                  event.keyCode !== 229
                ) {
                  event.preventDefault();
                  addHarnessMember();
                }
              }}
            />
          </label>
          <div className="flex items-center justify-between gap-2 @md:col-span-2">
            <p className="text-3xs text-muted-foreground">
              <T>No role yet. Roles, skills and MCP servers can be set later.</T>
            </p>
            <Button
              size="sm"
              variant="outline"
              disabled={harness === undefined || harnessModel.trim().length === 0}
              onClick={addHarnessMember}
            >
              <PlusIcon className="size-3.5" />
              <T>Add to team</T>
            </Button>
          </div>
        </div>
      )}
    </Container>
  );
}

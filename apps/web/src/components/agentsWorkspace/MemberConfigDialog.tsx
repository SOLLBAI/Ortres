import type { MarketplaceItem } from "@ortres/contracts";
import { T, useGT } from "gt-react";
import { CheckIcon } from "lucide-react";
import { useState } from "react";

import { cn } from "~/lib/utils";
import { installedMarketplaceItems } from "../marketplace/marketplace.logic";
import {
  capabilityEntries,
  enabledMcpTools,
  isToolOfServer,
  mcpToolKey,
  parseMcpToolKey,
  type CapabilityEntry,
} from "./capabilitySelection";
import { CapabilityRow } from "./CapabilityRow";
import {
  Dialog,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogPanel,
  DialogPopup,
  DialogTitle,
} from "../ui/dialog";
import { Button } from "../ui/button";
import { Input } from "../ui/input";
import { Select, SelectItem, SelectPopup, SelectTrigger, SelectValue } from "../ui/select";
import { Textarea } from "../ui/textarea";
import { isModelMissing, type ProviderOption } from "./agentForm";
import { AccessLevelPicker } from "./AccessLevelPicker";
import { AvatarPicker } from "./AvatarPicker";
import { ModelPicker } from "./ModelPicker";
import { SettingsGroup } from "./SettingsGroup";
import type { TeamMemberEntry, TeamMemberSettings } from "./teamDraft";
import { ROLE_COLORS, type WorkspaceAgent } from "./types";

const LABEL_CLASS = "text-xs font-medium text-foreground";

/** The values a member editor starts from: the existing agent, its overrides, or the harness. */
function initialMemberSettings(
  entry: TeamMemberEntry,
  agents: ReadonlyArray<WorkspaceAgent>,
): TeamMemberSettings {
  const source =
    entry.kind === "existing" ? agents.find((agent) => agent.id === entry.agentId) : undefined;
  const base: TeamMemberSettings =
    entry.kind === "existing"
      ? {
          name: source?.name,
          role: source?.role,
          specialization: source?.specialization,
          description: source?.description,
          avatar: source?.avatar,
          color: source?.color,
          providerInstanceId: source?.providerInstanceId,
          providerLabel: source?.providerLabel,
          model: source?.model,
          harness: source?.harness,
          instructions: source?.instructions,
          tools: source?.tools,
          skills: source?.skills,
          mcpServers: source?.mcpServers,
          mcpTools: source?.mcpTools,
          integrations: source?.integrations,
          memory: source?.memory,
          executionMode: source?.executionMode,
        }
      : {
          name: entry.name,
          color: entry.color,
          providerInstanceId: entry.providerInstanceId,
          providerLabel: entry.providerLabel,
          model: entry.model,
        };
  return { ...base, ...entry.settings };
}

function listWith(values: ReadonlyArray<string> | undefined, value: string, checked: boolean) {
  const current = values ?? [];
  return checked ? [...new Set([...current, value])] : current.filter((entry) => entry !== value);
}

/**
 * Edits one member before the team is created. Who it is stays open; the model, behaviour and
 * tools are folded. The values are applied to the agent copied into the team.
 */
export function MemberConfigDialog({
  open,
  onOpenChange,
  entry,
  agents,
  providerOptions,
  marketplaceItems,
  projectId = null,
  teamDefaultExecutionMode,
  environmentId,
  onSave,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  entry: TeamMemberEntry | null;
  agents: ReadonlyArray<WorkspaceAgent>;
  providerOptions: ReadonlyArray<ProviderOption>;
  marketplaceItems: ReadonlyArray<MarketplaceItem>;
  /** The project whose scoped marketplace installs apply. */
  projectId?: string | null;
  /** The team this member joins, for the team-default access option. */
  teamDefaultExecutionMode?: WorkspaceAgent["executionMode"] | undefined;
  /** Where managed policy comes from, to cap the access choices. */
  environmentId?: string | undefined;
  onSave: (settings: TeamMemberSettings) => void;
}) {
  if (entry === null) return null;
  return (
    <MemberConfigDialogContent
      entry={entry}
      open={open}
      onOpenChange={onOpenChange}
      agents={agents}
      providerOptions={providerOptions}
      marketplaceItems={marketplaceItems}
      projectId={projectId}
      teamDefaultExecutionMode={teamDefaultExecutionMode}
      environmentId={environmentId}
      onSave={onSave}
    />
  );
}

function MemberConfigDialogContent({
  open,
  onOpenChange,
  entry,
  agents,
  providerOptions,
  marketplaceItems,
  projectId = null,
  teamDefaultExecutionMode,
  environmentId,
  onSave,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  entry: TeamMemberEntry;
  agents: ReadonlyArray<WorkspaceAgent>;
  providerOptions: ReadonlyArray<ProviderOption>;
  marketplaceItems: ReadonlyArray<MarketplaceItem>;
  projectId?: string | null;
  teamDefaultExecutionMode?: WorkspaceAgent["executionMode"] | undefined;
  environmentId?: string | undefined;
  onSave: (settings: TeamMemberSettings) => void;
}) {
  const gt = useGT();
  const [values, setValues] = useState<TeamMemberSettings>(() =>
    initialMemberSettings(entry, agents),
  );
  const update = (patch: TeamMemberSettings) => setValues((current) => ({ ...current, ...patch }));
  const provider = providerOptions.find((option) => option.id === values.providerInstanceId);
  const scope = {
    projectId,
    agentId: entry.kind === "existing" ? entry.agentId : null,
  };
  const installedSkills = installedMarketplaceItems(marketplaceItems, "skill", scope);
  const installedMcpServers = installedMarketplaceItems(marketplaceItems, "mcp", scope);
  const installedIntegrations = installedMarketplaceItems(marketplaceItems, "integration", scope);
  const skillEntries = capabilityEntries(
    installedSkills.map((item) => ({ id: item.name, label: item.name })),
    values.skills ?? [],
  );
  const mcpServerEntries = capabilityEntries(
    installedMcpServers.map((item) => ({ id: item.id, label: item.name })),
    values.mcpServers ?? [],
  );
  const integrationEntries = capabilityEntries(
    installedIntegrations.map((item) => ({ id: item.id, label: item.name })),
    values.integrations ?? [],
  );
  const orphanToolEntries = capabilityEntries(
    [],
    (values.mcpTools ?? []).filter((key) => {
      const parts = parseMcpToolKey(key);
      return parts === null || !(values.mcpServers ?? []).includes(parts.serverId);
    }),
  );
  const toggleSkill = (name: string, checked: boolean) =>
    update({ skills: listWith(values.skills, name, checked) });
  const toggleMcp = (item: MarketplaceItem, checked: boolean) =>
    update({
      mcpServers: listWith(values.mcpServers, item.id, checked),
      mcpTools: checked
        ? values.mcpTools
        : (values.mcpTools ?? []).filter((key) => !isToolOfServer(key, item.id)),
    });
  const toggleMcpServerId = (id: string, checked: boolean) =>
    update({
      mcpServers: listWith(values.mcpServers, id, checked),
      mcpTools: checked
        ? values.mcpTools
        : (values.mcpTools ?? []).filter((key) => !isToolOfServer(key, id)),
    });
  const toggleMcpTool = (key: string, checked: boolean) =>
    update({ mcpTools: listWith(values.mcpTools, key, checked) });
  const toggleIntegration = (id: string, checked: boolean) =>
    update({ integrations: listWith(values.integrations, id, checked) });

  const toolCount =
    (values.skills?.length ?? 0) +
    (values.mcpServers?.length ?? 0) +
    (values.integrations?.length ?? 0);
  const unavailable =
    orphanToolEntries.length > 0 ||
    [skillEntries, mcpServerEntries, integrationEntries].some((entries) =>
      entries.some((capability) => capability.unavailable),
    );

  const apply = () => {
    onSave(values);
    onOpenChange(false);
  };

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogPopup className="max-w-2xl">
        <DialogHeader>
          <DialogTitle>{gt("Edit {name}", { name: values.name ?? "member" })}</DialogTitle>
          <DialogDescription>
            <T>Set how this member works before it joins the team.</T>
          </DialogDescription>
        </DialogHeader>
        <DialogPanel>
          <div className="grid gap-4 sm:grid-cols-2">
            <div className="grid gap-3 sm:col-span-2">
              <div className="min-w-0">
                <p className="text-xs font-medium">{values.name ?? gt("New member")}</p>
                <p className="text-3xs text-muted-foreground">
                  {values.role?.trim() || gt("No role yet")}
                </p>
              </div>
              <div className="grid gap-1">
                <span className={LABEL_CLASS}>
                  <T>Avatar</T>
                </span>
                <AvatarPicker
                  name={values.name ?? "Member"}
                  color={values.color ?? ROLE_COLORS[0]!}
                  value={values.avatar}
                  onChange={(avatar) => update({ avatar })}
                />
              </div>
              <div className="flex flex-wrap items-center gap-1.5">
                {ROLE_COLORS.map((swatch) => (
                  <button
                    key={swatch}
                    type="button"
                    aria-label={gt("Member color {color}", { color: swatch })}
                    aria-pressed={swatch === values.color}
                    className={cn(
                      "size-5 rounded-full border border-border transition-transform",
                      swatch === values.color &&
                        "ring-2 ring-ring ring-offset-1 ring-offset-background",
                    )}
                    style={{ backgroundColor: swatch }}
                    onClick={() => update({ color: swatch })}
                  />
                ))}
              </div>
            </div>

            <label className="grid content-start gap-1">
              <span className={LABEL_CLASS}>
                <T>Name</T>
              </span>
              <Input
                size="sm"
                value={values.name ?? ""}
                onValueChange={(name) => update({ name })}
              />
            </label>
            <label className="grid gap-1">
              <span className={LABEL_CLASS}>
                <T>Job title (optional)</T>
              </span>
              <Input
                size="sm"
                value={values.role ?? ""}
                aria-label={gt("Job title (optional)")}
                placeholder={gt("e.g. Backend developer, Code reviewer, Content writer")}
                onValueChange={(role) => update({ role })}
              />
              <span className="text-3xs leading-relaxed text-muted-foreground">
                <T>Shown under the name.</T>
              </span>
            </label>
            <label className="grid gap-1 sm:col-span-2">
              <span className={LABEL_CLASS}>
                <T>Description</T>
              </span>
              <Textarea
                value={values.description ?? ""}
                placeholder={gt("What this member handles, so teammates know when to ask it.")}
                onChange={(event) => update({ description: event.currentTarget.value })}
                rows={2}
              />
            </label>

            <div className="sm:col-span-2">
              <SettingsGroup
                title={gt("Model and access")}
                hint={gt("Which AI it uses and what it may do.")}
                status={
                  isModelMissing(
                    providerOptions,
                    values.providerInstanceId ?? "",
                    values.model ?? "",
                  )
                    ? { label: gt("Needs attention"), invalid: true }
                    : values.followsTeamAccess === false
                      ? { label: gt("Changed") }
                      : undefined
                }
                collapsible
              >
                <div className="grid gap-4 sm:grid-cols-2">
                  <label className="grid gap-1">
                    <span className={LABEL_CLASS}>
                      <T>Provider</T>
                    </span>
                    <Select
                      value={values.providerInstanceId ?? ""}
                      onValueChange={(value) => {
                        if (value === null) return;
                        const option = providerOptions.find((candidate) => candidate.id === value);
                        update({
                          providerInstanceId: value,
                          providerLabel: option?.label ?? values.providerLabel,
                          model: option?.models[0]?.slug ?? values.model,
                          harness: option?.label ?? values.harness,
                        });
                      }}
                    >
                      <SelectTrigger size="sm">
                        <SelectValue>{provider?.label ?? gt("No provider")}</SelectValue>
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
                      models={provider?.models ?? []}
                      value={values.model ?? ""}
                      onChange={(model) => update({ model })}
                    />
                  </label>
                  <div className="grid gap-1">
                    <span className={LABEL_CLASS}>
                      <T>Access</T>
                    </span>
                    <AccessLevelPicker
                      agent={{
                        executionMode: values.executionMode ?? "supervised",
                        ...(values.followsTeamAccess === undefined
                          ? {}
                          : { followsTeamAccess: values.followsTeamAccess }),
                      }}
                      group={
                        teamDefaultExecutionMode === undefined
                          ? null
                          : { defaultExecutionMode: teamDefaultExecutionMode }
                      }
                      environmentId={environmentId}
                      onChange={(patch) => update(patch)}
                    />
                    <span className="text-3xs leading-relaxed text-muted-foreground">
                      <T>What it may do without asking you.</T>
                    </span>
                  </div>
                </div>
              </SettingsGroup>
            </div>
            <div className="sm:col-span-2">
              <SettingsGroup
                title={gt("Behaviour")}
                hint={gt("How it does its work.")}
                status={
                  values.instructions?.trim() || values.specialization?.trim()
                    ? { label: gt("Filled in") }
                    : undefined
                }
                collapsible
              >
                <div className="grid gap-4 sm:grid-cols-2">
                  <label className="grid gap-1 sm:col-span-2">
                    <span className={LABEL_CLASS}>
                      <T>Instructions</T>
                    </span>
                    <Textarea
                      value={values.instructions ?? ""}
                      placeholder={gt("How this member should do its work.")}
                      onChange={(event) => update({ instructions: event.currentTarget.value })}
                      rows={3}
                    />
                  </label>

                  <label className="grid gap-1 sm:col-span-2">
                    <span className={LABEL_CLASS}>
                      <T>Best at</T>
                    </span>
                    <Input
                      size="sm"
                      value={values.specialization ?? ""}
                      onValueChange={(specialization) => update({ specialization })}
                    />
                  </label>
                </div>
              </SettingsGroup>
            </div>
            <div className="sm:col-span-2">
              <SettingsGroup
                title={gt("Tools and skills")}
                hint={gt("Extra things this agent can use.")}
                status={
                  unavailable
                    ? { label: gt("Needs attention"), invalid: true }
                    : toolCount > 0
                      ? { label: gt("{count} selected", { count: toolCount }) }
                      : undefined
                }
                collapsible
              >
                <div className="grid gap-4 sm:grid-cols-2">
                  <CapabilityList
                    title={gt("Skills")}
                    empty={gt("No installed skills")}
                    items={skillEntries.map((entry) => ({
                      ...entry,
                      onChange: (checked) => toggleSkill(entry.id, checked),
                    }))}
                  />
                  <CapabilityList
                    title={gt("Integrations")}
                    empty={gt("No installed integrations")}
                    items={integrationEntries.map((entry) => ({
                      ...entry,
                      onChange: (checked) => toggleIntegration(entry.id, checked),
                    }))}
                  />

                  <div className="grid gap-2 sm:col-span-2">
                    <span className={LABEL_CLASS}>
                      <T>MCP servers and tools</T>
                    </span>
                    {mcpServerEntries.length === 0 && orphanToolEntries.length === 0 ? (
                      <p className="text-2xs text-muted-foreground">
                        <T>No installed MCP servers</T>
                      </p>
                    ) : (
                      <>
                        {mcpServerEntries.map((entry) => {
                          const item = installedMcpServers.find(
                            (candidate) => candidate.id === entry.id,
                          );
                          const toolEntries =
                            item === undefined
                              ? []
                              : capabilityEntries(
                                  enabledMcpTools(item).map((tool) => ({
                                    id: mcpToolKey(item.id, tool.name),
                                    label: tool.name,
                                  })),
                                  (values.mcpTools ?? []).filter((key) =>
                                    isToolOfServer(key, item.id),
                                  ),
                                );
                          return (
                            <div key={entry.id} className="rounded-lg border border-border/60 p-2">
                              <CapabilityRow
                                entry={entry}
                                onChange={(checked) =>
                                  item === undefined
                                    ? toggleMcpServerId(entry.id, checked)
                                    : toggleMcp(item, checked)
                                }
                              />
                              {entry.checked && !entry.unavailable
                                ? toolEntries.map((tool) => (
                                    <div key={tool.id} className="ms-5 mt-1">
                                      <CapabilityRow
                                        compact
                                        entry={tool}
                                        onChange={(checked) => toggleMcpTool(tool.id, checked)}
                                      />
                                    </div>
                                  ))
                                : null}
                            </div>
                          );
                        })}
                        {orphanToolEntries.length === 0 ? null : (
                          <div className="pt-1">
                            <span className={LABEL_CLASS}>
                              <T>Unavailable tools</T>
                            </span>
                            {orphanToolEntries.map((entry) => (
                              <CapabilityRow
                                key={entry.id}
                                entry={{
                                  ...entry,
                                  label: parseMcpToolKey(entry.id)?.toolName ?? entry.label,
                                }}
                                onChange={(checked) => toggleMcpTool(entry.id, checked)}
                              />
                            ))}
                          </div>
                        )}
                      </>
                    )}
                  </div>
                </div>
              </SettingsGroup>
            </div>
          </div>
        </DialogPanel>
        <DialogFooter>
          <Button size="sm" variant="ghost-muted" onClick={() => onOpenChange(false)}>
            <T>Cancel</T>
          </Button>
          <Button size="sm" onClick={apply}>
            <CheckIcon className="size-3.5" />
            <T>Save member</T>
          </Button>
        </DialogFooter>
      </DialogPopup>
    </Dialog>
  );
}

function CapabilityList({
  title,
  empty,
  items,
}: {
  title: string;
  empty: string;
  items: ReadonlyArray<CapabilityEntry & { onChange: (checked: boolean) => void }>;
}) {
  return (
    <div className="grid content-start gap-1">
      <span className={LABEL_CLASS}>{title}</span>
      {items.length === 0 ? (
        <p className="text-2xs text-muted-foreground">{empty}</p>
      ) : (
        <div className="grid gap-0.5">
          {items.map((item) => (
            <CapabilityRow key={item.id} entry={item} onChange={item.onChange} />
          ))}
        </div>
      )}
    </div>
  );
}

import type { MarketplaceItem } from "@t3tools/contracts";
import { T, useGT } from "gt-react";
import { CheckIcon } from "lucide-react";
import { useState } from "react";

import { cn } from "~/lib/utils";
import { installedMarketplaceItems } from "../marketplace/marketplace.logic";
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
import { Checkbox } from "../ui/checkbox";
import { Input } from "../ui/input";
import { Select, SelectItem, SelectPopup, SelectTrigger, SelectValue } from "../ui/select";
import { Textarea } from "../ui/textarea";
import type { ProviderOption } from "./agentForm";
import { AvatarPicker } from "./AvatarPicker";
import { ModelPicker } from "./ModelPicker";
import { AgentAvatar } from "./WorkspaceChrome";
import type { TeamMemberEntry, TeamMemberSettings } from "./teamDraft";
import { ROLE_COLORS, type WorkspaceAgent } from "./types";

const LABEL_CLASS = "text-3xs font-medium uppercase tracking-widest text-muted-foreground";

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
 * Edits one member before the team is created: avatar, role, description, model, skills, MCP
 * servers and tools, and instructions. The values are applied to the agent copied into the team.
 */
export function MemberConfigDialog({
  open,
  onOpenChange,
  entry,
  agents,
  providerOptions,
  marketplaceItems,
  onSave,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  entry: TeamMemberEntry | null;
  agents: ReadonlyArray<WorkspaceAgent>;
  providerOptions: ReadonlyArray<ProviderOption>;
  marketplaceItems: ReadonlyArray<MarketplaceItem>;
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
  onSave,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  entry: TeamMemberEntry;
  agents: ReadonlyArray<WorkspaceAgent>;
  providerOptions: ReadonlyArray<ProviderOption>;
  marketplaceItems: ReadonlyArray<MarketplaceItem>;
  onSave: (settings: TeamMemberSettings) => void;
}) {
  const gt = useGT();
  const [values, setValues] = useState<TeamMemberSettings>(() =>
    initialMemberSettings(entry, agents),
  );
  const update = (patch: TeamMemberSettings) => setValues((current) => ({ ...current, ...patch }));
  const provider = providerOptions.find((option) => option.id === values.providerInstanceId);
  const skills = installedMarketplaceItems(marketplaceItems, "skill");
  const mcpServers = installedMarketplaceItems(marketplaceItems, "mcp");
  const integrations = installedMarketplaceItems(marketplaceItems, "integration");
  const knownSkills = new Set([...skills.map((item) => item.name), ...(values.skills ?? [])]);
  const toggleSkill = (name: string, checked: boolean) =>
    update({ skills: listWith(values.skills, name, checked) });
  const toggleMcp = (id: string, checked: boolean) =>
    update({ mcpServers: listWith(values.mcpServers, id, checked) });
  const toggleMcpTool = (name: string, checked: boolean) =>
    update({ mcpTools: listWith(values.mcpTools, name, checked) });
  const toggleIntegration = (id: string, checked: boolean) =>
    update({ integrations: listWith(values.integrations, id, checked) });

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
          \n{" "}
          <div className="grid gap-4 sm:grid-cols-2">
            <div className="grid gap-3 sm:col-span-2">
              <div className="flex items-center gap-3">
                <AgentAvatar
                  name={values.name ?? "Member"}
                  color={values.color ?? ROLE_COLORS[0]!}
                  avatar={values.avatar}
                  size="lg"
                />
                <div className="min-w-0">
                  <p className="text-xs font-medium">{values.name ?? gt("New member")}</p>
                  <p className="text-3xs text-muted-foreground">
                    {values.role?.trim() || gt("No role yet")}
                  </p>
                </div>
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

            <label className="grid gap-1">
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
                <T>Role</T>
              </span>
              <Input
                size="sm"
                value={values.role ?? ""}
                placeholder={gt("e.g. Engineer")}
                onValueChange={(role) => update({ role })}
              />
            </label>
            <label className="grid gap-1 sm:col-span-2">
              <span className={LABEL_CLASS}>
                <T>Specialization</T>
              </span>
              <Input
                size="sm"
                value={values.specialization ?? ""}
                onValueChange={(specialization) => update({ specialization })}
              />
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

            <label className="grid gap-1">
              <span className={LABEL_CLASS}>
                <T>Harness</T>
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
                  <SelectValue>{provider?.label ?? gt("No harness")}</SelectValue>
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

            <CapabilityList
              title={gt("Skills")}
              empty={gt("No installed skills")}
              items={[...knownSkills].map((name) => ({
                id: name,
                label: name,
                checked: (values.skills ?? []).includes(name),
                onChange: (checked) => toggleSkill(name, checked),
              }))}
            />
            <CapabilityList
              title={gt("Integrations")}
              empty={gt("No installed integrations")}
              items={integrations.map((item) => ({
                id: item.id,
                label: item.name,
                checked: (values.integrations ?? []).includes(item.id),
                onChange: (checked) => toggleIntegration(item.id, checked),
              }))}
            />

            <div className="grid gap-2 sm:col-span-2">
              <span className={LABEL_CLASS}>
                <T>MCP servers and tools</T>
              </span>
              {mcpServers.length === 0 ? (
                <p className="text-2xs text-muted-foreground">
                  <T>No installed MCP servers</T>
                </p>
              ) : (
                mcpServers.map((item) => {
                  const selected = (values.mcpServers ?? []).includes(item.id);
                  const tools = (item.installation?.tools ?? []).filter((tool) => tool.enabled);
                  return (
                    <div key={item.id} className="rounded-lg border border-border/60 p-2">
                      <label className="flex items-center gap-2 text-xs">
                        <Checkbox
                          checked={selected}
                          onCheckedChange={(checked) => toggleMcp(item.id, checked === true)}
                        />
                        <span className="min-w-0 flex-1 truncate">{item.name}</span>
                        <span className="text-3xs text-muted-foreground">{tools.length}</span>
                      </label>
                      {selected
                        ? tools.map((tool) => (
                            <label
                              key={tool.name}
                              className="ms-5 mt-1 flex items-center gap-2 text-3xs text-muted-foreground"
                            >
                              <Checkbox
                                checked={(values.mcpTools ?? []).includes(tool.name)}
                                onCheckedChange={(checked) =>
                                  toggleMcpTool(tool.name, checked === true)
                                }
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
          </div>
          \n{" "}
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
  items: ReadonlyArray<{
    id: string;
    label: string;
    checked: boolean;
    onChange: (checked: boolean) => void;
  }>;
}) {
  return (
    <div className="grid content-start gap-1">
      <span className={LABEL_CLASS}>{title}</span>
      {items.length === 0 ? (
        <p className="text-2xs text-muted-foreground">{empty}</p>
      ) : (
        <div className="grid gap-0.5">
          {items.map((item) => (
            <label key={item.id} className="flex items-center gap-2 text-xs">
              <Checkbox
                checked={item.checked}
                onCheckedChange={(checked) => item.onChange(checked === true)}
              />
              <span className="truncate">{item.label}</span>
            </label>
          ))}
        </div>
      )}
    </div>
  );
}

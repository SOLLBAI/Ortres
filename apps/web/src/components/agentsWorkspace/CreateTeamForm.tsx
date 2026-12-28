import { T, useGT, useMessages } from "gt-react";
import { CheckIcon, ChevronDownIcon, CrownIcon, PencilIcon, ShieldIcon, XIcon } from "lucide-react";
import { useState } from "react";

import { cn } from "~/lib/utils";
import { AppRouteModalClose } from "../AppRouteModal";
import { Button } from "../ui/button";
import { Input } from "../ui/input";
import { Textarea } from "../ui/textarea";
import type { MarketplaceItem } from "@ortres/contracts";
import type { ProviderOption } from "./agentForm";
import { ManagerSettingsPanel } from "./ManagerSettingsPanel";
import { MANAGER_DEFAULTS, type ManagerSettings } from "./managerPackage";
import { MemberConfigDialog } from "./MemberConfigDialog";
import { TeamMemberPicker } from "./TeamMemberPicker";
import { TEAM_TEMPLATES, type TeamTemplate } from "./teamTemplates";
import { ProviderModelLabel } from "./ProviderModelLabel";
import { AgentAvatar } from "./WorkspaceChrome";
import { agentHarnessLabel, modelLabelForSlug, modelTriggerLabelForSlug } from "./agentModelLabels";
import {
  buildTeamFromDraft,
  newHarnessMember,
  normalizeDeputy,
  TEAM_NAME_MAX_LENGTH,
  teamDraftProblems,
  uniqueMemberName,
  type TeamMemberEntry,
  type TeamMemberSettings,
} from "./teamDraft";
import { ROLE_COLORS, type WorkspaceAgent, type WorkspaceGroup } from "./types";

const LABEL_CLASS = "text-xs font-medium text-foreground";

/**
 * Create a team the way a chat app does: you are the leader, you pick members from the agents
 * you already have (or add a harness), and one AI member is the required manager. Only the team
 * name and members are on the page; the manager's tuning starts collapsed.
 */
export function CreateTeamForm({
  agents,
  teams = [],
  providerOptions,
  marketplaceItems,
  projectId = null,
  parentId,
  initialName,
  initialDescription,
  initialColor,
  initialRoles,
  onCancel,
  onCreate,
}: {
  agents: ReadonlyArray<WorkspaceAgent>;
  /** Existing teams, including deleted ones still in the undo window: their names are taken. */
  teams?: ReadonlyArray<Pick<WorkspaceGroup, "id" | "name" | "deletedAt">>;
  providerOptions: ReadonlyArray<ProviderOption>;
  marketplaceItems: ReadonlyArray<MarketplaceItem>;
  /** The project whose scoped marketplace installs apply. */
  projectId?: string | null;
  parentId: string | null;
  initialName: string;
  initialDescription: string;
  initialColor: string;
  /** Template roles only name the starting harness members; they get no role. */
  initialRoles: ReadonlyArray<string>;
  onCancel: () => void;
  onCreate: (team: { group: WorkspaceGroup; agents: ReadonlyArray<WorkspaceAgent> }) => void;
}) {
  const gt = useGT();
  const messages = useMessages();
  const defaultProvider = providerOptions[0];
  const [name, setName] = useState(initialName);
  const [description, setDescription] = useState(initialDescription);
  const [color, setColor] = useState(initialColor);
  const [members, setMembers] = useState<ReadonlyArray<TeamMemberEntry>>(() =>
    initialRoles.map((role, index) =>
      newHarnessMember({
        name: role.replace(/\s*Agent$/, "") || role,
        providerInstanceId: defaultProvider?.id ?? "",
        providerLabel: defaultProvider?.label ?? "ACP",
        model: defaultProvider?.models[0]?.slug ?? "",
        index,
      }),
    ),
  );
  const [deputyKey, setDeputyKey] = useState<string | null>(() => members[0]?.key ?? null);
  // Members still as a template made them; picking another template replaces only these.
  const [templateKeys, setTemplateKeys] = useState<ReadonlyArray<string>>(() =>
    members.map((member) => member.key),
  );
  const [template, setTemplate] = useState<{
    id: string;
    name: string;
    description: string;
  } | null>(null);
  // The manager comes packaged with defaults; the form lets the user change the editable part.
  const [manager, setManager] = useState<ManagerSettings>(MANAGER_DEFAULTS);
  const [advancedOpen, setAdvancedOpen] = useState(false);
  const [editingKey, setEditingKey] = useState<string | null>(null);
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const effectiveDeputy = normalizeDeputy(members, deputyKey);
  const draft = {
    name,
    description,
    color,
    members,
    deputyKey: effectiveDeputy,
    decidePolicy: manager.decidePolicy,
    manager,
  };
  const problems = teamDraftProblems(draft, teams);
  const editingMember = members.find((member) => member.key === editingKey) ?? null;

  const setMemberList = (next: ReadonlyArray<TeamMemberEntry>) => {
    setMembers(next);
    setDeputyKey((current) => normalizeDeputy(next, current));
  };

  const describe = (member: TeamMemberEntry) => {
    const settings = member.settings ?? {};
    if (member.kind === "harness") {
      const providerInstanceId = settings.providerInstanceId ?? member.providerInstanceId;
      return {
        name: settings.name?.trim() || member.name,
        detail: (
          <ProviderModelLabel
            provider={providerOptions.find((option) => option.id === providerInstanceId)}
            // The picker's own label, not the stored slug ("11/deepseek/…").
            model={modelTriggerLabelForSlug(
              providerOptions,
              providerInstanceId,
              settings.model ?? member.model,
            )}
          />
        ),
        color: settings.color ?? member.color,
        avatar: settings.avatar,
        role: settings.role?.trim() || gt("No role yet"),
        skills: settings.skills?.length ?? 0,
        mcp: settings.mcpServers?.length ?? 0,
      };
    }
    const agent = agents.find((candidate) => candidate.id === member.agentId);
    const name = settings.name?.trim() || agent?.name || gt("Missing agent");
    // Member settings override the agent on create, so the row shows them first.
    const providerInstanceId = settings.providerInstanceId ?? agent?.providerInstanceId;
    const model = settings.model ?? agent?.model;
    return {
      name,
      detail:
        agent === undefined ? null : (
          <ProviderModelLabel
            provider={providerOptions.find((option) => option.id === providerInstanceId)}
            model={
              modelLabelForSlug(providerOptions, providerInstanceId, model) ||
              agentHarnessLabel(agent)
            }
          />
        ),
      color: settings.color ?? agent?.color ?? ROLE_COLORS[0]!,
      avatar: settings.avatar ?? agent?.avatar,
      role: settings.role?.trim() || agent?.role || gt("No role yet"),
      skills: settings.skills?.length ?? agent?.skills.length ?? 0,
      mcp: settings.mcpServers?.length ?? agent?.mcpServers?.length ?? 0,
    };
  };

  const applyTemplate = (next: TeamTemplate | null) => {
    const own = members.filter((member) => !templateKeys.includes(member.key));
    const taken = own.map((member) => describe(member).name);
    const added = (next?.members ?? []).map((entry, index) => {
      const memberName = uniqueMemberName(messages(entry.name), taken);
      taken.push(memberName);
      return newHarnessMember({
        name: memberName,
        providerInstanceId: defaultProvider?.id ?? "",
        providerLabel: defaultProvider?.label ?? "",
        model: defaultProvider?.models[0]?.slug ?? "",
        index: own.length + index,
        settings: {
          instructions: entry.instructions,
          ...(entry.job === undefined ? {} : { role: messages(entry.job) }),
        },
      });
    });
    setMemberList([...added, ...own]);
    if (added[0] !== undefined) setDeputyKey(added[0].key);
    setTemplateKeys(added.map((member) => member.key));

    // A name or description the user typed stays; an empty or template-given one follows.
    const teamName =
      next === null
        ? ""
        : uniqueMemberName(
            messages(next.name),
            teams.map((team) => team.name),
          );
    const teamDescription = next === null ? "" : messages(next.description);
    if (name.trim() === "" || name === template?.name) setName(teamName);
    if (description.trim() === "" || description === template?.description) {
      setDescription(teamDescription);
    }
    setTemplate(
      next === null ? null : { id: next.id, name: teamName, description: teamDescription },
    );
  };

  const updateMemberSettings = (key: string, settings: TeamMemberSettings) => {
    // An edited member is the user's own now.
    setTemplateKeys((current) => current.filter((entry) => entry !== key));
    setMembers((current) =>
      current.map((member) => {
        if (member.key !== key) return member;
        if (member.kind === "harness") {
          return {
            ...member,
            name: settings.name?.trim() || member.name,
            providerInstanceId: settings.providerInstanceId ?? member.providerInstanceId,
            providerLabel: settings.providerLabel ?? member.providerLabel,
            model: settings.model ?? member.model,
            color: settings.color ?? member.color,
            settings: { ...member.settings, ...settings },
          };
        }
        return { ...member, settings: { ...member.settings, ...settings } };
      }),
    );
  };

  const create = () => {
    if (submitting) return;
    const team = buildTeamFromDraft(draft, agents, parentId);
    if (team === null) {
      setError(gt("A member you picked is no longer available. Remove it and try again."));
      return;
    }
    setError(null);
    setSubmitting(true);
    try {
      onCreate(team);
    } catch {
      setSubmitting(false);
      setError(gt("The team could not be created. Try again."));
    }
  };

  return (
    <div className="flex min-h-0 min-w-0 flex-1 flex-col">
      <header className="flex h-12 shrink-0 items-center gap-3 border-b border-border px-4">
        <div className="min-w-0 flex-1">
          <p className="truncate text-sm font-semibold">{gt("Create a team")}</p>
          <p className="truncate text-3xs text-muted-foreground">
            {gt("You lead the team. The manager gets your messages and hands out the work.")}
          </p>
        </div>
        <AppRouteModalClose />
      </header>

      <div className="scrollbar-gutter-both min-h-0 flex-1 overflow-y-auto p-4 sm:p-6">
        <div className="mx-auto grid max-w-2xl gap-5">
          {defaultProvider === undefined ? null : (
            <section className="grid gap-2">
              <span className={LABEL_CLASS}>
                <T>Start from a template</T>
              </span>
              <div className="flex flex-wrap gap-1.5">
                {[null, ...TEAM_TEMPLATES].map((entry) => {
                  const selected = (entry?.id ?? null) === (template?.id ?? null);
                  return (
                    <Button
                      key={entry?.id ?? "empty"}
                      type="button"
                      size="sm"
                      variant={selected ? "secondary" : "outline"}
                      aria-pressed={selected}
                      onClick={() => {
                        if (!selected) applyTemplate(entry);
                      }}
                    >
                      {entry === null ? gt("Empty team") : messages(entry.name)}
                    </Button>
                  );
                })}
              </div>
              <p className="text-3xs text-muted-foreground">
                {template === null
                  ? gt("Or pick your own members below.")
                  : gt("{summary} You can change everything before creating the team.", {
                      summary: messages(
                        TEAM_TEMPLATES.find((entry) => entry.id === template.id)!.description,
                      ),
                    })}
              </p>
            </section>
          )}

          <section className="grid gap-3 sm:grid-cols-[auto_1fr] sm:items-start">
            <AgentAvatar name={name || gt("Team")} color={color} size="lg" square />
            <div className="grid gap-2">
              <label className="grid gap-1">
                <span className={LABEL_CLASS}>
                  <T>Team name</T>
                </span>
                <Input
                  size="sm"
                  value={name}
                  maxLength={TEAM_NAME_MAX_LENGTH}
                  placeholder={gt("e.g. Development Team")}
                  onValueChange={setName}
                  autoFocus
                />
                {problems.includes("duplicate-name") ? (
                  <span role="alert" className="text-2xs text-destructive">
                    <T>Another team already has this name.</T>
                  </span>
                ) : null}
                {problems.includes("deleted-name") ? (
                  <span role="alert" className="text-2xs text-destructive">
                    <T>
                      A deleted team still waiting for undo uses this name. Undo it, or pick another
                      name.
                    </T>
                  </span>
                ) : null}
              </label>
              <div className="flex flex-wrap items-center gap-1.5">
                {ROLE_COLORS.map((swatch) => (
                  <button
                    key={swatch}
                    type="button"
                    aria-label={gt("Team color {color}", { color: swatch })}
                    aria-pressed={swatch === color}
                    className={cn(
                      "size-5 rounded-full border border-border transition-transform",
                      swatch === color && "ring-2 ring-ring ring-offset-1 ring-offset-background",
                    )}
                    style={{ backgroundColor: swatch }}
                    onClick={() => setColor(swatch)}
                  />
                ))}
              </div>
              <Textarea
                value={description}
                placeholder={gt("What is this team for? (optional)")}
                onChange={(event) => setDescription(event.currentTarget.value)}
                rows={2}
              />
            </div>
          </section>

          <section className="grid gap-2">
            <div className="flex items-baseline justify-between gap-2">
              <span className={LABEL_CLASS}>
                <T>Members</T>
              </span>
              <span className="text-3xs text-muted-foreground">
                <T>Pick one as the manager</T>
              </span>
            </div>
            <div className="rounded-xl border border-border bg-card/50">
              <div className="flex items-center gap-2.5 border-b border-border/60 px-3 py-2.5">
                <span className="grid size-8 shrink-0 place-items-center rounded-full bg-primary/15 text-primary">
                  <CrownIcon className="size-4" />
                </span>
                <span className="min-w-0 flex-1">
                  <span className="block text-xs font-medium">
                    <T>You</T>
                  </span>
                  <span className="block text-3xs text-muted-foreground">
                    <T>Team leader · always part of the team</T>
                  </span>
                </span>
              </div>
              {members.length === 0 ? (
                <p className="px-3 py-4 text-center text-2xs text-muted-foreground">
                  <T>Add an existing agent or a new one below; one of them becomes your manager.</T>
                </p>
              ) : (
                members.map((member) => {
                  const info = describe(member);
                  const isManager = member.key === effectiveDeputy;
                  return (
                    <div
                      key={member.key}
                      className="flex items-center gap-2.5 border-b border-border/60 px-3 py-2 last:border-b-0"
                    >
                      <button
                        type="button"
                        role="radio"
                        aria-checked={isManager}
                        aria-label={gt("Make {name} the manager", { name: info.name })}
                        className={cn(
                          "grid size-4 shrink-0 place-items-center rounded-full border transition-colors",
                          isManager
                            ? "border-primary bg-primary text-primary-foreground"
                            : "border-border text-transparent hover:border-primary/60",
                        )}
                        onClick={() => setDeputyKey(member.key)}
                      >
                        <CheckIcon className="size-2.5" />
                      </button>
                      <AgentAvatar
                        name={info.name}
                        color={info.color}
                        avatar={info.avatar}
                        size="sm"
                      />
                      <span className="min-w-0 flex-1">
                        <span className="flex items-center gap-1">
                          <span className="truncate text-xs font-medium">{info.name}</span>
                          {isManager ? (
                            <span className="inline-flex items-center gap-0.5 rounded bg-primary/10 px-1 text-4xs font-medium text-primary">
                              <ShieldIcon className="size-2.5" />
                              <T>Manager</T>
                            </span>
                          ) : null}
                          {member.kind === "harness" ? (
                            <span className="rounded bg-muted px-1 text-4xs text-muted-foreground">
                              <T>New</T>
                            </span>
                          ) : null}
                        </span>
                        <span className="block truncate text-3xs text-muted-foreground">
                          {info.detail}
                          {info.skills > 0
                            ? ` · ${gt("{count, plural, one {{count} skill} other {{count} skills}}", { count: info.skills })}`
                            : ""}
                          {info.mcp > 0
                            ? ` · ${gt("{count, plural, one {{count} extra tool} other {{count} extra tools}}", { count: info.mcp })}`
                            : ""}
                        </span>
                      </span>
                      <Button
                        aria-label={gt("Edit {name}", { name: info.name })}
                        size="icon-sm"
                        variant="ghost"
                        onClick={() => setEditingKey(member.key)}
                      >
                        <PencilIcon className="size-3.5" />
                      </Button>
                      <Button
                        aria-label={gt("Remove {name}", { name: info.name })}
                        size="icon-sm"
                        variant="ghost"
                        onClick={() =>
                          setMemberList(members.filter((entry) => entry.key !== member.key))
                        }
                      >
                        <XIcon className="size-3.5" />
                      </Button>
                    </div>
                  );
                })
              )}
            </div>
            <TeamMemberPicker
              agents={agents}
              providerOptions={providerOptions}
              members={members}
              onChange={setMemberList}
              embedded
            />
            <p className="text-3xs text-muted-foreground">
              <T>The manager gets your messages and hands the work to the others.</T>
            </p>
          </section>

          <section className="rounded-xl border border-border bg-card/40">
            <button
              type="button"
              aria-expanded={advancedOpen}
              className="flex w-full items-center gap-3 px-3 py-2.5 text-left"
              onClick={() => setAdvancedOpen((current) => !current)}
            >
              <span className="min-w-0 flex-1">
                <span className="block text-xs font-medium">
                  <T>Advanced settings</T>
                </span>
                <span className="block truncate text-3xs text-muted-foreground">
                  {JSON.stringify(manager) === JSON.stringify(MANAGER_DEFAULTS)
                    ? gt("The recommended settings work for most teams.")
                    : gt("Changed from the recommended settings.")}
                </span>
              </span>
              <ChevronDownIcon
                className={cn(
                  "size-4 shrink-0 text-muted-foreground transition-transform",
                  advancedOpen && "rotate-180",
                )}
              />
            </button>
            {advancedOpen ? (
              <div className="border-t border-border/60 p-3">
                <ManagerSettingsPanel
                  value={manager}
                  onChange={(patch) => setManager((current) => ({ ...current, ...patch }))}
                  providers={providerOptions}
                />
              </div>
            ) : null}
          </section>
        </div>
      </div>

      <footer className="flex h-14 shrink-0 items-center gap-2 border-t border-border px-4">
        <Button size="sm" variant="ghost-muted" onClick={onCancel}>
          <T>Cancel</T>
        </Button>
        <span className="ms-auto truncate text-3xs text-muted-foreground">
          {error !== null ? (
            <span className="text-destructive">{error}</span>
          ) : problems.includes("missing-name") ? (
            gt("Name the team to continue.")
          ) : problems.includes("duplicate-name") ? (
            gt("Another team already has this name.")
          ) : problems.includes("deleted-name") ? (
            gt(
              "A deleted team still waiting for undo uses this name. Undo it, or pick another name.",
            )
          ) : problems.includes("missing-deputy") ? (
            gt("Add an AI member to be your manager.")
          ) : (
            gt(
              "{count, plural, one {{count} AI member} other {{count} AI members}} · you lead, {manager} is the manager.",
              {
                count: members.length,
                manager: members.find((member) => member.key === effectiveDeputy)
                  ? describe(members.find((member) => member.key === effectiveDeputy)!).name
                  : "",
              },
            )
          )}
        </span>
        <Button size="sm" disabled={problems.length > 0 || submitting} onClick={create}>
          <CheckIcon className="size-3.5" />
          <T>Create team</T>
        </Button>
      </footer>

      <MemberConfigDialog
        open={editingMember !== null}
        onOpenChange={(next) => {
          if (!next) setEditingKey(null);
        }}
        entry={editingMember}
        agents={agents}
        providerOptions={providerOptions}
        marketplaceItems={marketplaceItems}
        projectId={projectId}
        onSave={(settings) => {
          if (editingKey !== null) updateMemberSettings(editingKey, settings);
        }}
      />
    </div>
  );
}

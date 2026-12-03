import { T, useGT } from "gt-react";
import { CheckIcon, CrownIcon, ShieldIcon, XIcon } from "lucide-react";
import { useState } from "react";

import { cn } from "~/lib/utils";
import { AppRouteModalClose } from "../AppRouteModal";
import { Button } from "../ui/button";
import { Input } from "../ui/input";
import { Textarea } from "../ui/textarea";
import type { ProviderOption } from "./agentForm";
import { TeamMemberPicker } from "./TeamMemberPicker";
import { AgentAvatar } from "./WorkspaceChrome";
import {
  buildTeamFromDraft,
  newHarnessMember,
  normalizeDeputy,
  teamDraftProblems,
  type TeamMemberEntry,
} from "./teamDraft";
import {
  ROLE_COLORS,
  type DeputyDecisionPolicy,
  type WorkspaceAgent,
  type WorkspaceGroup,
} from "./types";

const LABEL_CLASS = "text-3xs font-medium uppercase tracking-widest text-muted-foreground";

/**
 * Create a group the way a chat app does: you are the leader, you pick members from the agents
 * you already have (or add a harness with just a name), and one AI member is the required deputy.
 * Skills and MCP servers are left for later.
 */
export function CreateTeamForm({
  agents,
  providerOptions,
  parentId,
  initialName,
  initialDescription,
  initialColor,
  initialRoles,
  onCancel,
  onCreate,
}: {
  agents: ReadonlyArray<WorkspaceAgent>;
  providerOptions: ReadonlyArray<ProviderOption>;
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
        model: defaultProvider?.models[0] ?? "",
        index,
      }),
    ),
  );
  const [deputyKey, setDeputyKey] = useState<string | null>(() => members[0]?.key ?? null);
  const [decidePolicy, setDecidePolicy] = useState<DeputyDecisionPolicy>("balanced");
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const effectiveDeputy = normalizeDeputy(members, deputyKey);
  const draft = {
    name,
    description,
    color,
    members,
    deputyKey: effectiveDeputy,
    decidePolicy,
  };
  const problems = teamDraftProblems(draft);

  const setMemberList = (next: ReadonlyArray<TeamMemberEntry>) => {
    setMembers(next);
    setDeputyKey((current) => normalizeDeputy(next, current));
  };

  const describe = (member: TeamMemberEntry) => {
    if (member.kind === "harness") {
      return {
        name: member.name,
        detail: `${member.providerLabel}${member.model ? ` · ${member.model}` : ""}`,
        color: member.color,
      };
    }
    const agent = agents.find((candidate) => candidate.id === member.agentId);
    return {
      name: agent?.name ?? gt("Missing agent"),
      detail: agent ? `${agent.role} · ${agent.harness || agent.providerLabel}` : "",
      color: agent?.color ?? ROLE_COLORS[0]!,
    };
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
            {gt("You lead the team. Pick members and choose one AI deputy.")}
          </p>
        </div>
        <AppRouteModalClose />
      </header>

      <div className="scrollbar-gutter-both min-h-0 flex-1 overflow-y-auto p-4 sm:p-6">
        <div className="mx-auto grid max-w-2xl gap-5">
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
                  placeholder={gt("e.g. Development Team")}
                  onValueChange={setName}
                  autoFocus
                />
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
            <span className={LABEL_CLASS}>
              <T>Members</T>
            </span>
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
                  <T>Add at least one AI member below; one of them becomes your deputy.</T>
                </p>
              ) : (
                members.map((member) => {
                  const info = describe(member);
                  const isDeputy = member.key === effectiveDeputy;
                  return (
                    <div
                      key={member.key}
                      className="flex items-center gap-2.5 border-b border-border/60 px-3 py-2 last:border-b-0"
                    >
                      <AgentAvatar name={info.name} color={info.color} size="sm" />
                      <span className="min-w-0 flex-1">
                        <span className="flex items-center gap-1">
                          <span className="truncate text-xs font-medium">{info.name}</span>
                          {isDeputy ? (
                            <span className="inline-flex items-center gap-0.5 rounded bg-primary/10 px-1 text-4xs font-medium text-primary">
                              <ShieldIcon className="size-2.5" />
                              <T>Deputy</T>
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
                        </span>
                      </span>
                      {isDeputy ? null : (
                        <Button
                          size="micro"
                          variant="ghost"
                          onClick={() => setDeputyKey(member.key)}
                        >
                          <T>Make deputy</T>
                        </Button>
                      )}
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
            <p className="text-3xs text-muted-foreground">
              <T>
                The deputy is required: it receives team messages and hands work to the other
                members for you.
              </T>
            </p>
          </section>

          <section className="grid gap-2">
            <div className="flex items-baseline justify-between gap-2">
              <span className={LABEL_CLASS}>
                <T>Deputy questions</T>
              </span>
              <span className="text-3xs text-muted-foreground">
                <T>How much the deputy decides before asking you</T>
              </span>
            </div>
            <div className="grid gap-1.5 sm:grid-cols-3">
              {(
                [
                  {
                    value: "decide",
                    label: gt("Decide and report"),
                    hint: gt("The deputy answers work questions and tells you what it chose."),
                  },
                  {
                    value: "balanced",
                    label: gt("Ask when unsure"),
                    hint: gt("The deputy decides when it can and asks you otherwise."),
                  },
                  {
                    value: "ask",
                    label: gt("Ask me first"),
                    hint: gt(
                      "The deputy asks you before answering questions that change the plan.",
                    ),
                  },
                ] as const satisfies ReadonlyArray<{
                  value: DeputyDecisionPolicy;
                  label: string;
                  hint: string;
                }>
              ).map((option) => (
                <button
                  key={option.value}
                  type="button"
                  aria-pressed={decidePolicy === option.value}
                  className={cn(
                    "rounded-md border border-border px-2.5 py-2 text-left transition-colors",
                    decidePolicy === option.value
                      ? "border-primary/60 bg-primary/5"
                      : "hover:bg-muted/50",
                  )}
                  onClick={() => setDecidePolicy(option.value)}
                >
                  <span className="block text-2xs font-medium">{option.label}</span>
                  <span className="mt-0.5 block text-3xs leading-relaxed text-muted-foreground">
                    {option.hint}
                  </span>
                </button>
              ))}
            </div>
          </section>

          <TeamMemberPicker
            agents={agents}
            providerOptions={providerOptions}
            members={members}
            onChange={setMemberList}
          />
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
          ) : problems.includes("missing-deputy") ? (
            gt("Add an AI member to be your deputy.")
          ) : (
            gt("{count} AI members · you lead, {deputy} is deputy.", {
              count: members.length,
              deputy: members.find((member) => member.key === effectiveDeputy)
                ? describe(members.find((member) => member.key === effectiveDeputy)!).name
                : "",
            })
          )}
        </span>
        <Button size="sm" disabled={problems.length > 0 || submitting} onClick={create}>
          <CheckIcon className="size-3.5" />
          <T>Create team</T>
        </Button>
      </footer>
    </div>
  );
}

import { sourceControlClients } from "@ortres/client-runtime/source-control-clients";
import type { EnvironmentProject } from "@ortres/client-runtime/state/models";
import type { IssueCandidatesTarget } from "@ortres/client-runtime/state/issues";
import { IssueTrackerKind, type PullRequestActor } from "@ortres/contracts";
import { T, useGT } from "gt-react";
import { UserCheckIcon, UsersIcon } from "lucide-react";
import { useState } from "react";

import {
  MenuItem,
  MenuRadioGroup,
  MenuRadioItem,
  MenuSearchInput,
  MenuSub,
  MenuSubPopup,
  MenuSubTrigger,
} from "~/components/ui/menu";
import { useIssueFilterCandidates } from "~/state/issues";

import { PullRequestActorAvatar } from "../pullRequest/pullRequestPresentation";
import { matchesChoice, VISIBLE_CHOICES } from "./IssueListFilterPickers";

/** Each repository once: its members are the same whichever server reads them. */
export function assigneeScopes(
  projects: ReadonlyArray<EnvironmentProject>,
  scopedProject: EnvironmentProject | undefined,
): ReadonlyArray<IssueCandidatesTarget> {
  const scopes = new Map<string, IssueCandidatesTarget>();
  for (const project of scopedProject === undefined ? projects : [scopedProject]) {
    for (const { tracker, host, scope } of sourceControlClients.issueBindings(
      project.repositoryIdentity,
    )) {
      const key = `${host} ${scope}`.toLowerCase();
      if (scopes.has(key)) continue;
      scopes.set(key, {
        environmentId: project.environmentId,
        input: {
          projectId: project.id,
          tracker: IssueTrackerKind.make(String(tracker)),
          host,
          scope,
        },
      });
    }
  }
  return [...scopes.values()];
}

/** Whose work the list shows: everyone's, or one person's. */
export function AssignedToFilter(props: {
  scopes: ReadonlyArray<IssueCandidatesTarget>;
  /** People on the rows already shown, for a host whose members cannot be listed. */
  listed: ReadonlyArray<PullRequestActor>;
  value: string | undefined;
  /** The filter is the signed-in account, which an older link or saved view names as "me". */
  mine?: boolean;
  onChange: (value: string | undefined) => void;
}) {
  const gt = useGT();
  return (
    <MenuSub>
      <MenuSubTrigger>
        <UserCheckIcon aria-hidden className="size-3.5" />
        <span className="flex-1">
          <T>Assigned to</T>
        </span>
        <span className="min-w-0 max-w-32 truncate text-xs text-muted-foreground">
          {props.value ?? (props.mine ? gt("me") : gt("Anyone"))}
        </span>
      </MenuSubTrigger>
      <MenuSubPopup>
        {/* Mounted only while open, so members are read then: one request per repository. */}
        <AssigneeChoices {...props} />
      </MenuSubPopup>
    </MenuSub>
  );
}

function AssigneeChoices(props: {
  scopes: ReadonlyArray<IssueCandidatesTarget>;
  listed: ReadonlyArray<PullRequestActor>;
  value: string | undefined;
  mine?: boolean;
  onChange: (value: string | undefined) => void;
}) {
  const gt = useGT();
  const [query, setQuery] = useState("");
  const known = useIssueFilterCandidates(props.scopes);
  const people = new Map(
    [
      ...(props.value === undefined
        ? []
        : [{ login: props.value, name: null, avatarUrl: null } satisfies PullRequestActor]),
      ...props.listed,
      ...known.assignees,
    ].map((actor) => [actor.login.toLowerCase(), actor] as const),
  );
  const needle = query.trim().toLowerCase();
  const visible = [...people.values()]
    .filter((actor) => matchesChoice(needle, actor.login, actor.name))
    .toSorted((left, right) => left.login.localeCompare(right.login))
    .slice(0, VISIBLE_CHOICES);
  return (
    <>
      <MenuSearchInput
        autoFocus
        busy={known.isPending}
        value={query}
        onChange={(event) => setQuery(event.currentTarget.value)}
        placeholder={gt("Search people")}
        aria-label={gt("Search people")}
      />
      <MenuRadioGroup
        value={props.mine ? null : (props.value?.toLowerCase() ?? "")}
        onValueChange={(next: string) => props.onChange(people.get(next)?.login)}
      >
        <MenuRadioItem value="" closeOnClick>
          <span className="flex min-w-0 items-center gap-2">
            <UsersIcon aria-hidden className="size-3.5" />
            {gt("Anyone")}
          </span>
        </MenuRadioItem>
        {visible.map((actor) => (
          <MenuRadioItem key={actor.login} value={actor.login.toLowerCase()} closeOnClick>
            <span className="flex min-w-0 items-center gap-2">
              <PullRequestActorAvatar actor={actor} className="size-3.5" />
              <span className="min-w-0 flex-1 truncate">
                {actor.login}
                {actor.name ? <span className="text-muted-foreground"> · {actor.name}</span> : null}
              </span>
            </span>
          </MenuRadioItem>
        ))}
      </MenuRadioGroup>
      {known.error !== null && !known.isPending ? (
        <MenuItem disabled>
          <T>The people could not be read</T>
        </MenuItem>
      ) : null}
      {known.truncated ? (
        <MenuItem disabled>
          <T>More people exist than are listed here.</T>
        </MenuItem>
      ) : null}
    </>
  );
}

import type { EnvironmentId, ProjectId } from "@t3tools/contracts";

import {
  readPullRequestListPreferences,
  writePullRequestListPreferences,
} from "./pullRequestListPreferences";

export interface ProjectScopeOption {
  readonly environmentId: EnvironmentId;
  readonly projectId: ProjectId;
  readonly title: string;
  readonly environmentLabel: string;
}

export interface ProjectScopeSelection {
  readonly environmentId: EnvironmentId;
  readonly projectId: ProjectId;
}

type PreferenceStorage = Pick<Storage, "getItem" | "setItem">;

/**
 * The project the list filters remembered, but only while it is still one of `options`.
 *
 * A project that was deleted, or whose environment no longer offers pull requests and issues,
 * is dropped rather than restored, so entering from the rail can never scope a page to nothing.
 */
export function rememberedProjectScope(
  options: ReadonlyArray<ProjectScopeOption>,
  storage?: PreferenceStorage,
): ProjectScopeSelection | null {
  const { environmentId, projectId } = readPullRequestListPreferences(storage);
  if (!projectId) return null;
  const match = options.find(
    (option) =>
      option.projectId === projectId &&
      (environmentId === undefined || option.environmentId === environmentId),
  );
  return match === undefined
    ? null
    : { environmentId: match.environmentId, projectId: match.projectId };
}

/** Remembers a project selection for both list pages, leaving their other filters alone. */
export function rememberProjectScope(
  selection: ProjectScopeSelection,
  storage?: PreferenceStorage,
): void {
  writePullRequestListPreferences(
    {
      ...readPullRequestListPreferences(storage),
      environmentId: selection.environmentId,
      projectId: selection.projectId,
    },
    storage,
  );
}

/** Drops the remembered project so the next visit starts on all projects. */
export function forgetProjectScope(storage?: PreferenceStorage): void {
  const {
    environmentId: _environmentId,
    projectId: _projectId,
    ...rest
  } = readPullRequestListPreferences(storage);
  writePullRequestListPreferences(rest, storage);
}

/**
 * The URL wins when it names a project that still exists; otherwise the remembered one takes over.
 * Returning null leaves the page on all projects.
 */
export function resolveProjectScopeSelection(input: {
  readonly current: ProjectScopeSelection | null;
  readonly remembered: ProjectScopeSelection | null;
}): ProjectScopeSelection | null {
  return input.current ?? input.remembered;
}

import { scopeProjectRef, scopeThreadRef } from "@ortres/client-runtime/environment";
import { canCreateProjectInEnvironment } from "@ortres/client-runtime/operations/projects";
import {
  findProjectByPath,
  inferProjectTitleFromPath,
  isExplicitRelativeProjectPath,
  isUnsupportedWindowsProjectPath,
  resolveProjectPathForDispatch,
} from "@ortres/client-runtime/state/projects";
import {
  isAtomCommandInterrupted,
  settlePromise,
  squashAtomCommandFailure,
} from "@ortres/client-runtime/state/runtime";
import { getLatestThreadForProject } from "@ortres/client-runtime/state/thread-sort";
import { AuthOrchestrationOperateScope, type EnvironmentId } from "@ortres/contracts";
import { useNavigate } from "@tanstack/react-router";
import { msg } from "gt-react";

import { m } from "~/i18n/messages";

import { stackedThreadToast, toastManager } from "../components/ui/toast";
import { newProjectId } from "../lib/utils";
import { useProjects, useVisibleThreadShells } from "../state/entities";
import { useEnvironments } from "../state/environments";
import { projectEnvironment } from "../state/projects";
import { readEnvironmentScope } from "../state/session";
import { useAtomCommand } from "../state/use-atom-command";
import { useOrchestrationCommand } from "../state/use-orchestration-command";
import { buildThreadRouteParams } from "../threadRoutes";
import { useNewThreadHandler } from "./useHandleNewThread";
import { reportProjectFailure } from "./useProjectGroupUpdate";
import { useClientSettings } from "./useSettings";

export interface AddProjectAtPathInput {
  readonly environmentId: EnvironmentId;
  readonly rawCwd: string;
  readonly platform: string;
  readonly currentProjectCwd: string | null;
  /** Open a thread in the project once it exists. A team move keeps the current chat instead. */
  readonly openThread?: boolean;
}

export interface AddedProjectPath {
  readonly environmentId: EnvironmentId;
  readonly projectId: string;
  readonly title: string;
  readonly workspaceRoot: string;
}

export type AddProjectAtPathResult =
  | ({ readonly added: true } & AddedProjectPath)
  | { readonly added: false };

export type AddProjectPathResolution =
  | { readonly kind: "path"; readonly cwd: string }
  | { readonly kind: "empty" }
  | { readonly kind: "invalid"; readonly message: string };

export function resolveAddProjectPath(
  input: Pick<AddProjectAtPathInput, "rawCwd" | "platform" | "currentProjectCwd">,
): AddProjectPathResolution {
  const trimmed = input.rawCwd.trim();
  if (isUnsupportedWindowsProjectPath(trimmed, input.platform)) {
    return {
      kind: "invalid",
      message: m(msg("Windows-style paths are only supported on Windows.")),
    };
  }
  if (isExplicitRelativeProjectPath(trimmed) && !input.currentProjectCwd) {
    return { kind: "invalid", message: m(msg("Relative paths require an active project.")) };
  }
  const cwd = resolveProjectPathForDispatch(input.rawCwd, input.currentProjectCwd);
  return cwd.length === 0 ? { kind: "empty" } : { kind: "path", cwd };
}

function toastError(title: string, description: string) {
  toastManager.add(stackedThreadToast({ type: "error", title, description }));
}

function errorDescription(error: unknown) {
  return error instanceof Error ? error.message : m(msg("An error occurred."));
}

export interface AddProjectPathTarget {
  readonly id: string;
  readonly environmentId: string;
  readonly title: string;
  readonly workspaceRoot: string;
  readonly archivedAt?: string | null | undefined;
}

export type AddProjectTargetResolution<T extends AddProjectPathTarget> =
  | { readonly kind: "existing"; readonly project: T }
  | { readonly kind: "new"; readonly cwd: string; readonly title: string }
  | { readonly kind: "invalid"; readonly message: string }
  | { readonly kind: "empty" };

/**
 * Resolves what adding a folder does: reopen the project already there or create one. Kept pure
 * so the team picker and the project pickers agree on when a folder is already a project.
 */
export function resolveAddProjectTarget<T extends AddProjectPathTarget>(input: {
  readonly projects: ReadonlyArray<T>;
  readonly environmentId: EnvironmentId;
  readonly rawCwd: string;
  readonly platform: string;
  readonly currentProjectCwd: string | null;
}): AddProjectTargetResolution<T> {
  const resolution = resolveAddProjectPath(input);
  if (resolution.kind !== "path") return resolution;
  const existing = findProjectByPath(
    input.projects.filter((project) => project.environmentId === input.environmentId),
    resolution.cwd,
  );
  if (existing !== undefined) return { kind: "existing", project: existing };
  return {
    kind: "new",
    cwd: resolution.cwd,
    title: inferProjectTitleFromPath(resolution.cwd),
  };
}

/**
 * Adds the folder at a path as a project, or reopens the project already there.
 * By default it then opens a thread in it; `openThread: false` stops at the project.
 */
export function useAddProjectAtPath() {
  const navigate = useNavigate();
  const { environments } = useEnvironments();
  const projects = useProjects();
  const threads = useVisibleThreadShells();
  const sortOrder = useClientSettings((settings) => settings.sidebarThreadSortOrder);
  const handleNewThread = useNewThreadHandler();
  const createProject = useAtomCommand(projectEnvironment.create, { reportFailure: false });
  const updateProject = useOrchestrationCommand(projectEnvironment.update, {
    label: "project unarchive",
  });

  return async (input: AddProjectAtPathInput): Promise<AddProjectAtPathResult> => {
    const environment = environments.find(
      (candidate) => candidate.environmentId === input.environmentId,
    );
    if (!canCreateProjectInEnvironment(environment?.connection.phase)) {
      toastError(
        "Environment unavailable",
        `${environment?.label ?? "The selected environment"} is not connected.`,
      );
      return { added: false };
    }

    const target = resolveAddProjectTarget({
      projects,
      environmentId: input.environmentId,
      rawCwd: input.rawCwd,
      platform: input.platform,
      currentProjectCwd: input.currentProjectCwd,
    });
    if (target.kind === "invalid") {
      toastError("Failed to add project", target.message);
      return { added: false };
    }
    if (target.kind === "empty") return { added: false };
    const openThread = input.openThread !== false;

    if (target.kind === "existing") {
      const existing = target.project;
      // Adding an archived project's folder again brings the project back.
      if (existing.archivedAt != null) {
        const unarchiveResult = await updateProject({
          environmentId: existing.environmentId,
          input: { projectId: existing.id, archived: false },
        });
        reportProjectFailure(m(msg("Failed to unarchive project")), unarchiveResult);
      }
      if (!openThread) {
        return {
          added: true,
          environmentId: input.environmentId,
          projectId: existing.id,
          title: existing.title,
          workspaceRoot: existing.workspaceRoot,
        };
      }
      const latestThread = getLatestThreadForProject(
        threads.filter((thread) => thread.environmentId === existing.environmentId),
        existing.id,
        sortOrder,
      );
      if (latestThread && latestThread.settledOverride !== "settled") {
        await navigate({
          to: "/$environmentId/$threadId",
          params: buildThreadRouteParams(
            scopeThreadRef(latestThread.environmentId, latestThread.id),
          ),
        });
        return {
          added: true,
          environmentId: input.environmentId,
          projectId: existing.id,
          title: existing.title,
          workspaceRoot: existing.workspaceRoot,
        };
      }
      const navigationResult = await settlePromise(() =>
        handleNewThread(scopeProjectRef(existing.environmentId, existing.id)),
      );
      if (navigationResult._tag === "Failure") {
        toastError(
          "Failed to open project",
          errorDescription(squashAtomCommandFailure(navigationResult)),
        );
        return { added: false };
      }
      return {
        added: true,
        environmentId: input.environmentId,
        projectId: existing.id,
        title: existing.title,
        workspaceRoot: existing.workspaceRoot,
      };
    }

    if (!readEnvironmentScope(input.environmentId, AuthOrchestrationOperateScope)) {
      toastError("Cannot add project", "This connection cannot add projects.");
      return { added: false };
    }
    const projectId = newProjectId();
    const createResult = await createProject({
      environmentId: input.environmentId,
      input: {
        projectId,
        title: target.title,
        workspaceRoot: target.cwd,
        createWorkspaceRootIfMissing: true,
        defaultModelSelection: null,
      },
    });
    if (createResult._tag === "Failure") {
      if (!isAtomCommandInterrupted(createResult)) {
        toastError(
          "Failed to add project",
          errorDescription(squashAtomCommandFailure(createResult)),
        );
      }
      return { added: false };
    }
    const added: AddedProjectPath = {
      environmentId: input.environmentId,
      projectId,
      title: target.title,
      workspaceRoot: target.cwd,
    };
    if (!openThread) return { added: true, ...added };

    const navigationResult = await settlePromise(() =>
      handleNewThread(scopeProjectRef(input.environmentId, projectId)),
    );
    if (navigationResult._tag === "Failure") {
      toastError(
        "Failed to add project",
        errorDescription(squashAtomCommandFailure(navigationResult)),
      );
      return { added: false };
    }
    return { added: true, ...added };
  };
}

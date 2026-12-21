import {
  canCreateProjectInEnvironment,
  getAddProjectInitialQuery,
} from "@ortres/client-runtime/operations/projects";
import type { EnvironmentId } from "@ortres/contracts";
import { useGT } from "gt-react";

import { getEnvironmentBrowsePlatform } from "../components/CommandPalette.logic";
import { desktopLocalBackendId, isDesktopLocalConnectionTarget } from "../connection/desktopLocal";
import { useDesktopLocalBootstraps } from "../connection/useDesktopLocalBootstraps";
import { readLocalApi } from "../localApi";
import { useEnvironments, usePrimaryEnvironmentId } from "../state/environments";
import { type AddedProjectPath, useAddProjectAtPath } from "./useAddProjectAtPath";

export type OpenProjectFolderResult =
  | ({ readonly kind: "added" } & AddedProjectPath)
  | { readonly kind: "cancelled" }
  | { readonly kind: "fallback" };

export interface NativeProjectFolderTarget {
  readonly environmentId: EnvironmentId;
  readonly targetEnvironmentId: string;
}

export function resolveNativeProjectFolderTarget(input: {
  readonly environmentId: EnvironmentId | null;
  readonly primaryEnvironmentId: EnvironmentId | null;
  readonly hasDesktopBridge: boolean;
  readonly canCreateProject: boolean;
  readonly isDesktopLocal: boolean;
  readonly isWsl: boolean;
  readonly desktopInstanceId: string | null;
}): NativeProjectFolderTarget | null {
  const environmentId = input.environmentId ?? input.primaryEnvironmentId;
  if (environmentId === null || !input.hasDesktopBridge || !input.canCreateProject || input.isWsl) {
    return null;
  }
  if (environmentId === input.primaryEnvironmentId) {
    return { environmentId, targetEnvironmentId: environmentId };
  }
  if (input.isDesktopLocal && input.desktopInstanceId !== null) {
    return { environmentId, targetEnvironmentId: input.desktopInstanceId };
  }
  return null;
}

export interface OpenProjectFolderOptions {
  readonly environmentId?: EnvironmentId;
  readonly initialPath?: string | null;
  /** Open a thread in the added project. A team move keeps the current chat instead. */
  readonly openThread?: boolean;
}

export type PickedNativeFolder =
  | { readonly kind: "picked"; readonly path: string; readonly environmentId: EnvironmentId }
  | { readonly kind: "cancelled" }
  | { readonly kind: "fallback" };

/** The native desktop folder picker for an environment, or "fallback" where it cannot open. */
export function usePickNativeFolder() {
  const gt = useGT();
  const { environments } = useEnvironments();
  const primaryEnvironmentId = usePrimaryEnvironmentId();
  const desktopLocalBootstraps = useDesktopLocalBootstraps();

  return async (
    options: { readonly environmentId?: EnvironmentId; readonly initialPath?: string | null } = {},
  ): Promise<PickedNativeFolder> => {
    const requestedEnvironmentId = options.environmentId ?? null;
    const environmentId = requestedEnvironmentId ?? primaryEnvironmentId;
    const environment = environments.find((candidate) => candidate.environmentId === environmentId);
    const backendId = environment ? desktopLocalBackendId(environment.entry.target) : null;
    const desktopInstanceId =
      environment?.displayUrl === null || environment?.displayUrl === undefined
        ? null
        : (desktopLocalBootstraps.find(
            (bootstrap) => bootstrap.httpBaseUrl === environment.displayUrl,
          )?.id ?? null);
    const target = resolveNativeProjectFolderTarget({
      environmentId: requestedEnvironmentId,
      primaryEnvironmentId,
      hasDesktopBridge: typeof window !== "undefined" && window.desktopBridge !== undefined,
      canCreateProject: canCreateProjectInEnvironment(environment?.connection.phase),
      isDesktopLocal:
        environment !== undefined && isDesktopLocalConnectionTarget(environment.entry.target),
      isWsl: backendId?.startsWith("wsl:") === true,
      desktopInstanceId,
    });
    const api = readLocalApi();
    if (target === null || api === undefined) return { kind: "fallback" };

    const initialPath =
      options.initialPath ??
      getAddProjectInitialQuery(environment?.serverConfig?.settings.addProjectBaseDirectory);
    let pickedPath: string | null;
    try {
      pickedPath = await api.dialogs.pickFolder({
        targetEnvironmentId: target.targetEnvironmentId,
        title: gt("Choose a project folder"),
        ...(initialPath.trim().length > 0 ? { initialPath } : {}),
      });
    } catch {
      return { kind: "fallback" };
    }
    if (pickedPath === null) return { kind: "cancelled" };
    return { kind: "picked", path: pickedPath, environmentId: target.environmentId };
  };
}

/** Opens the native desktop picker for a local target, or asks the caller to use its in-app browser. */
export function useOpenProjectFolder() {
  const { environments } = useEnvironments();
  const pickNativeFolder = usePickNativeFolder();
  const addProjectAtPath = useAddProjectAtPath();

  return async (options: OpenProjectFolderOptions = {}): Promise<OpenProjectFolderResult> => {
    const picked = await pickNativeFolder({
      ...(options.environmentId === undefined ? {} : { environmentId: options.environmentId }),
      ...(options.initialPath === undefined ? {} : { initialPath: options.initialPath }),
    });
    if (picked.kind !== "picked") return picked;
    const environment = environments.find(
      (candidate) => candidate.environmentId === picked.environmentId,
    );
    const added = await addProjectAtPath({
      environmentId: picked.environmentId,
      rawCwd: picked.path,
      platform: getEnvironmentBrowsePlatform(environment?.serverConfig?.environment.platform.os),
      currentProjectCwd: null,
      ...(options.openThread === undefined ? {} : { openThread: options.openThread }),
    });
    return added.added ? { kind: "added", ...added } : { kind: "cancelled" };
  };
}

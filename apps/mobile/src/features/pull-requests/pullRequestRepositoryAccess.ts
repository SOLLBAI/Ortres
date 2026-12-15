import type { EnvironmentProject } from "@ortres/client-runtime/state/models";
import type { EnvironmentId, ProjectId, SourceControlProviderKind } from "@ortres/contracts";

/** The provider settings page that fixes a repository the host would not authorize. */
export interface RepositoryAccessFix {
  readonly environmentId: EnvironmentId;
  readonly kind: SourceControlProviderKind;
}

/** A listing error as the merged list carries it; the synthetic helpers have no project. */
type AccessError = {
  readonly projectId?: ProjectId | undefined;
  readonly reason?: string | null | undefined;
  readonly environmentId: EnvironmentId;
};

type AccessProject = Pick<EnvironmentProject, "id" | "environmentId" | "repositoryIdentity">;

/**
 * A listing error the client can act on: the project's own repository is already reachable through
 * the server's signed-in forge app but is not in the host's authorized list, so the provider page
 * that picks repositories fixes it. Signing in alone does not, and every other error stays text.
 */
export function repositoryAccessFix(
  error: AccessError,
  projects: ReadonlyArray<AccessProject>,
): RepositoryAccessFix | null {
  if (error.reason !== "repository-not-authorized") return null;
  const project = projects.find(
    (candidate) =>
      candidate.id === error.projectId && candidate.environmentId === error.environmentId,
  );
  const kind = project?.repositoryIdentity?.provider;
  return kind === undefined || kind === null ? null : { environmentId: error.environmentId, kind };
}

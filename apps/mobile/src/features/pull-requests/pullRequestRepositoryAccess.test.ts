import type { EnvironmentId, ProjectId, SourceControlProviderKind } from "@ortres/contracts";
import { describe, expect, it } from "vite-plus/test";

import { repositoryAccessFix, type RepositoryAccessFix } from "./pullRequestRepositoryAccess";

const environmentId = "env-1" as EnvironmentId;
const projectId = "proj-1" as ProjectId;
const github = "github" as SourceControlProviderKind;

function project(overrides: {
  readonly id?: ProjectId;
  readonly environmentId?: EnvironmentId;
  readonly provider?: SourceControlProviderKind | null;
}) {
  return {
    id: overrides.id ?? projectId,
    environmentId: overrides.environmentId ?? environmentId,
    repositoryIdentity:
      overrides.provider === undefined
        ? undefined
        : overrides.provider === null
          ? null
          : {
              canonicalKey: "github.com/octo/repo",
              locator: {
                source: "git-remote" as const,
                remoteName: "origin",
                remoteUrl: "https://github.com/octo/repo.git",
              },
              provider: overrides.provider,
            },
  };
}

describe("repositoryAccessFix", () => {
  it("points at the provider page of the project that was refused", () => {
    const fix: RepositoryAccessFix | null = repositoryAccessFix(
      { projectId, environmentId, reason: "repository-not-authorized" },
      [project({ provider: github })],
    );
    expect(fix).toEqual({ environmentId, kind: github });
  });

  it("ignores errors that signing in does not fix", () => {
    expect(
      repositoryAccessFix({ projectId, environmentId, reason: undefined }, [
        project({ provider: github }),
      ]),
    ).toBeNull();
  });

  it("ignores a project without a repository identity", () => {
    expect(
      repositoryAccessFix({ projectId, environmentId, reason: "repository-not-authorized" }, [
        project({ provider: null }),
      ]),
    ).toBeNull();
    expect(
      repositoryAccessFix({ projectId, environmentId, reason: "repository-not-authorized" }, [
        project({}),
      ]),
    ).toBeNull();
  });

  it("ignores another environment's lookalike project", () => {
    expect(
      repositoryAccessFix({ projectId, environmentId, reason: "repository-not-authorized" }, [
        project({ provider: github, environmentId: "env-2" as EnvironmentId }),
      ]),
    ).toBeNull();
  });
});

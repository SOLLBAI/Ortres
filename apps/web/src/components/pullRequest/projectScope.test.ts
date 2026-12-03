import type { EnvironmentId, ProjectId } from "@t3tools/contracts";
import { describe, expect, it } from "vite-plus/test";

import {
  readPullRequestListPreferences,
  writePullRequestListPreferences,
} from "./pullRequestListPreferences";
import {
  forgetProjectScope,
  rememberedProjectScope,
  rememberProjectScope,
  resolveProjectScopeSelection,
  type ProjectScopeOption,
} from "./projectScope";

function memoryStorage() {
  const values = new Map<string, string>();
  return {
    getItem: (key: string) => values.get(key) ?? null,
    setItem: (key: string, value: string) => {
      values.set(key, value);
    },
  };
}

const environmentId = "env-1" as EnvironmentId;
const projectId = (id: string) => id as ProjectId;
const option = (id: string): ProjectScopeOption => ({
  environmentId,
  projectId: projectId(id),
  title: id,
  environmentLabel: "Local",
});

describe("remembered project", () => {
  it("restores a remembered project that is still offered", () => {
    const storage = memoryStorage();
    rememberProjectScope({ environmentId, projectId: projectId("project-1") }, storage);

    expect(rememberedProjectScope([option("project-1"), option("project-2")], storage)).toEqual({
      environmentId,
      projectId: "project-1",
    });
  });

  it("drops a remembered project that no longer exists", () => {
    const storage = memoryStorage();
    rememberProjectScope({ environmentId, projectId: projectId("gone") }, storage);

    expect(rememberedProjectScope([option("project-1")], storage)).toBeNull();
  });

  it("leaves the other list filters alone", () => {
    const storage = memoryStorage();
    writePullRequestListPreferences(
      { involvement: "authored", state: "merged", q: "login" },
      storage,
    );
    rememberProjectScope({ environmentId, projectId: projectId("project-1") }, storage);

    expect(readPullRequestListPreferences(storage)).toMatchObject({
      involvement: "authored",
      state: "merged",
      q: "login",
      environmentId,
      projectId: "project-1",
    });
  });

  it("forgets the project so it is not restored on the next visit", () => {
    const storage = memoryStorage();
    writePullRequestListPreferences(
      { involvement: "authored", state: "merged", q: "login" },
      storage,
    );
    rememberProjectScope({ environmentId, projectId: projectId("project-1") }, storage);

    forgetProjectScope(storage);

    expect(rememberedProjectScope([option("project-1")], storage)).toBeNull();
    const preferences = readPullRequestListPreferences(storage);
    expect(preferences).toMatchObject({ involvement: "authored", state: "merged", q: "login" });
    expect(preferences).not.toHaveProperty("projectId");
    expect(preferences).not.toHaveProperty("environmentId");
  });

  it("keeps the URL's project ahead of the remembered one", () => {
    const current = { environmentId, projectId: projectId("project-2") };
    const remembered = { environmentId, projectId: projectId("project-1") };
    expect(resolveProjectScopeSelection({ current, remembered })).toEqual(current);
    expect(resolveProjectScopeSelection({ current: null, remembered })).toEqual(remembered);
    expect(resolveProjectScopeSelection({ current: null, remembered: null })).toBeNull();
  });
});

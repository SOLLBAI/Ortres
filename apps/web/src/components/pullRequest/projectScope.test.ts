import type { EnvironmentId, ProjectId } from "@ortres/contracts";
import { describe, expect, it } from "vite-plus/test";

import {
  CLEARED_PULL_REQUEST_LIST_FILTERS,
  pullRequestListPreferences,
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

  it("leaves the chosen order alone", () => {
    const storage = memoryStorage();
    writePullRequestListPreferences({ involvement: "all", state: "open", sort: "newest" }, storage);
    rememberProjectScope({ environmentId, projectId: projectId("project-1") }, storage);

    expect(readPullRequestListPreferences(storage)).toMatchObject({
      sort: "newest",
      environmentId,
      projectId: "project-1",
    });
  });

  it("forgets the project so it is not restored on the next visit", () => {
    const storage = memoryStorage();
    writePullRequestListPreferences({ involvement: "all", state: "open", sort: "newest" }, storage);
    rememberProjectScope({ environmentId, projectId: projectId("project-1") }, storage);

    forgetProjectScope(storage);

    expect(rememberedProjectScope([option("project-1")], storage)).toBeNull();
    const preferences = readPullRequestListPreferences(storage);
    expect(preferences).toMatchObject({ sort: "newest" });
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

const everyFilter = {
  involvement: "reviewing",
  state: "closed",
  environmentId,
  projectId: projectId("project-1"),
  host: "github.com",
  q: "login",
  draft: "only",
  review: "approved",
  checks: "failing",
  author: "octocat",
  assignedTo: "octocat",
  labels: ["bug"],
  sort: "newest",
} as const;

describe("filters from an earlier visit", () => {
  // regression: SOLLBAI/Ortres#3799 a remembered "Review requested" hid every open pull request
  it("keeps the project and order, and drops what would hide pull requests", () => {
    const remembered = {
      involvement: "all",
      state: "open",
      environmentId,
      projectId: "project-1",
      sort: "newest",
    };
    const saved = memoryStorage();
    writePullRequestListPreferences(everyFilter, saved);
    expect(readPullRequestListPreferences(saved)).toEqual(remembered);

    // Saved by a version that still remembered every filter.
    const older = memoryStorage();
    older.setItem("t3.pullRequests.preferences", JSON.stringify(everyFilter));
    expect(readPullRequestListPreferences(older)).toEqual(remembered);
  });
});

describe("clear filters", () => {
  it("drops every filter and keeps the project, search and order", () => {
    expect(
      pullRequestListPreferences({ ...everyFilter, ...CLEARED_PULL_REQUEST_LIST_FILTERS }),
    ).toEqual({
      involvement: "all",
      state: "open",
      environmentId,
      projectId: "project-1",
      q: "login",
      sort: "newest",
    });
  });
});

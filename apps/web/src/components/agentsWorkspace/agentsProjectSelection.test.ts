import { describe, expect, it } from "vite-plus/test";

import {
  agentsWorkspaceProjectKey,
  resolveAgentsWorkspaceProject,
} from "./agentsProjectSelection";

const project = (
  environmentId: string,
  id: string,
  overrides: { title?: string; archivedAt?: string } = {},
) => ({
  environmentId,
  id,
  title: overrides.title ?? id,
  workspaceRoot: `/work/${id}`,
  archivedAt: overrides.archivedAt,
});

describe("agents workspace project selection", () => {
  it("keys a project by environment and project id", () => {
    expect(agentsWorkspaceProjectKey(project("env-a", "project-1"))).toBe("env-a:project-1");
    // Two environments can carry the same project id; the key still tells them apart.
    expect(agentsWorkspaceProjectKey(project("env-b", "project-1"))).toBe("env-b:project-1");
  });

  it("opens the remembered project instead of the first one", () => {
    const projects = [project("env-a", "first"), project("env-a", "second")];
    expect(resolveAgentsWorkspaceProject(projects, "env-a:second")?.id).toBe("second");
  });

  it("falls back to the first active project when the remembered one is gone", () => {
    const projects = [
      project("env-a", "first", { archivedAt: "2026-01-01T00:00:00.000Z" }),
      project("env-a", "second"),
    ];
    expect(resolveAgentsWorkspaceProject(projects, "env-a:removed")?.id).toBe("second");
    expect(resolveAgentsWorkspaceProject(projects, null)?.id).toBe("second");
  });

  it("does not open an archived project even when it is remembered", () => {
    const projects = [
      project("env-a", "archived", { archivedAt: "2026-01-01T00:00:00.000Z" }),
      project("env-a", "active"),
    ];
    expect(resolveAgentsWorkspaceProject(projects, "env-a:archived")?.id).toBe("active");
  });

  it("returns null when there is no project", () => {
    expect(resolveAgentsWorkspaceProject([], "env-a:any")).toBeNull();
  });
});

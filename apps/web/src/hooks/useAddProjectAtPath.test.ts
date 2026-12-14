import { EnvironmentId } from "@ortres/contracts";
import { describe, expect, it } from "vite-plus/test";

import { resolveAddProjectPath, resolveAddProjectTarget } from "./useAddProjectAtPath";

const environmentId = EnvironmentId.make("environment-1");
const otherEnvironmentId = EnvironmentId.make("environment-2");

function project(overrides: {
  readonly id: string;
  readonly environmentId: EnvironmentId;
  readonly workspaceRoot: string;
}) {
  return { title: overrides.id, ...overrides };
}

describe("resolveAddProjectPath", () => {
  it.each([
    {
      input: { rawCwd: "C:\\code\\app", platform: "Linux", currentProjectCwd: null },
      expected: {
        kind: "invalid",
        message: "Windows-style paths are only supported on Windows.",
      },
    },
    {
      input: { rawCwd: "./app", platform: "Linux", currentProjectCwd: null },
      expected: { kind: "invalid", message: "Relative paths require an active project." },
    },
    {
      input: { rawCwd: "../app", platform: "Linux", currentProjectCwd: "/home/me/web" },
      expected: { kind: "path", cwd: "/home/me/app" },
    },
    {
      input: { rawCwd: "  /home/me/app/ ", platform: "Linux", currentProjectCwd: null },
      expected: { kind: "path", cwd: "/home/me/app" },
    },
    {
      input: { rawCwd: "   ", platform: "Linux", currentProjectCwd: null },
      expected: { kind: "empty" },
    },
  ])("resolves $input.rawCwd", ({ input, expected }) => {
    expect(resolveAddProjectPath(input)).toEqual(expected);
  });
});

describe("resolveAddProjectTarget", () => {
  const at = (rawCwd: string, projects = [] as ReturnType<typeof project>[]) =>
    resolveAddProjectTarget({
      projects,
      environmentId,
      rawCwd,
      platform: "Linux",
      currentProjectCwd: null,
    });

  it("creates a project for a folder that is not one yet", () => {
    const existing = project({
      id: "existing",
      environmentId,
      workspaceRoot: "/home/me/existing",
    });

    expect(at("/home/me/new-app/", [existing])).toEqual({
      kind: "new",
      cwd: "/home/me/new-app",
      title: "new-app",
    });
  });

  it("reopens the project already at the folder", () => {
    const existing = project({
      id: "existing",
      environmentId,
      workspaceRoot: "/home/me/existing",
    });

    expect(at("/home/me/existing/", [existing])).toEqual({
      kind: "existing",
      project: existing,
    });
  });

  it("ignores a project at the same folder in another environment", () => {
    const elsewhere = project({
      id: "elsewhere",
      environmentId: otherEnvironmentId,
      workspaceRoot: "/home/me/shared",
    });

    expect(at("/home/me/shared", [elsewhere])).toEqual({
      kind: "new",
      cwd: "/home/me/shared",
      title: "shared",
    });
  });
});

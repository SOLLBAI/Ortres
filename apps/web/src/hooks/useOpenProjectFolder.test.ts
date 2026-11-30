import { EnvironmentId, PickFolderOptionsSchema } from "@t3tools/contracts";
import * as Schema from "effect/Schema";
import { describe, expect, it } from "vite-plus/test";

import { resolveNativeProjectFolderTarget } from "./useOpenProjectFolder";

const primaryEnvironmentId = EnvironmentId.make("primary");
const localEnvironmentId = EnvironmentId.make("env-local");
const remoteEnvironmentId = EnvironmentId.make("env-remote");
const decodePickFolderOptions = Schema.decodeSync(PickFolderOptionsSchema);

function target(overrides: Partial<Parameters<typeof resolveNativeProjectFolderTarget>[0]> = {}) {
  return resolveNativeProjectFolderTarget({
    environmentId: null,
    primaryEnvironmentId,
    hasDesktopBridge: true,
    canCreateProject: true,
    isDesktopLocal: false,
    isWsl: false,
    desktopInstanceId: null,
    ...overrides,
  });
}

describe("resolveNativeProjectFolderTarget", () => {
  it("uses the primary environment for a native desktop picker", () => {
    expect(target()).toEqual({
      environmentId: primaryEnvironmentId,
      targetEnvironmentId: primaryEnvironmentId,
    });
  });

  it("routes a desktop-local target through its desktop backend instance", () => {
    expect(
      target({
        environmentId: localEnvironmentId,
        isDesktopLocal: true,
        desktopInstanceId: "local:secondary",
      }),
    ).toEqual({
      environmentId: localEnvironmentId,
      targetEnvironmentId: "local:secondary",
    });
  });

  it("falls back without a desktop bridge", () => {
    expect(target({ hasDesktopBridge: false })).toBeNull();
  });

  it("falls back when the primary environment is unavailable", () => {
    expect(target({ primaryEnvironmentId: null })).toBeNull();
    expect(target({ canCreateProject: false })).toBeNull();
  });

  it("keeps remote and SSH targets in the in-app browser", () => {
    expect(target({ environmentId: remoteEnvironmentId })).toBeNull();
  });

  it("preserves the optional native dialog title", () => {
    expect(
      decodePickFolderOptions({
        title: "Choose a project folder",
      }),
    ).toEqual({ title: "Choose a project folder" });
  });

  it("keeps WSL targets in the in-app browser", () => {
    expect(target({ isWsl: true })).toBeNull();
    expect(
      target({
        environmentId: localEnvironmentId,
        isDesktopLocal: true,
        isWsl: true,
        desktopInstanceId: "wsl:Ubuntu",
      }),
    ).toBeNull();
  });
});

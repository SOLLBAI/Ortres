import { EnvironmentId, ProviderDriverKind, type ProviderInstanceConfig } from "@t3tools/contracts";
import { describe, expect, it } from "vite-plus/test";

import {
  enabledHarnessInstance,
  harnessScanOnEnvironmentChange,
} from "./DetectedHarnessesSection.logic";

const environmentA = EnvironmentId.make("environment-a");
const environmentB = EnvironmentId.make("environment-b");

describe("harnessScanOnEnvironmentChange", () => {
  it("keeps the scan on the machine it ran on", () => {
    expect(
      harnessScanOnEnvironmentChange({
        scannedEnvironmentId: environmentA,
        environmentId: environmentA,
        requested: true,
      }),
    ).toBe("keep");
  });

  it("drops the previous machine's scan when no scan was requested", () => {
    expect(
      harnessScanOnEnvironmentChange({
        scannedEnvironmentId: environmentA,
        environmentId: environmentB,
        requested: false,
      }),
    ).toBe("reset");
  });

  it("rescans the new machine after a scan was requested", () => {
    expect(
      harnessScanOnEnvironmentChange({
        scannedEnvironmentId: environmentA,
        environmentId: environmentB,
        requested: true,
      }),
    ).toBe("rescan");
  });
});

const driver = ProviderDriverKind.make("claudeAgent");

describe("enabledHarnessInstance", () => {
  it("creates a plain instance when none is saved", () => {
    expect(enabledHarnessInstance({ driver, existing: undefined, binaryPath: undefined })).toEqual({
      driver,
      enabled: true,
    });
    expect(
      enabledHarnessInstance({ driver, existing: undefined, binaryPath: "/usr/bin/claude" }),
    ).toEqual({ driver, enabled: true, config: { binaryPath: "/usr/bin/claude" } });
  });

  it("keeps everything saved on a disabled instance and only turns it on", () => {
    const existing: ProviderInstanceConfig = {
      driver,
      enabled: false,
      displayName: "Work Claude",
      accentColor: "#ff0000",
      config: { homePath: "/home/work", launchArgs: "--verbose" },
    };

    expect(enabledHarnessInstance({ driver, existing, binaryPath: "/usr/bin/claude" })).toEqual({
      driver,
      enabled: true,
      displayName: "Work Claude",
      accentColor: "#ff0000",
      config: {
        homePath: "/home/work",
        launchArgs: "--verbose",
        binaryPath: "/usr/bin/claude",
      },
    });
  });

  it("keeps a binary path the user already chose", () => {
    const existing: ProviderInstanceConfig = {
      driver,
      enabled: false,
      config: { binaryPath: "/opt/custom/claude" },
    };

    expect(enabledHarnessInstance({ driver, existing, binaryPath: "/usr/bin/claude" })).toEqual({
      driver,
      enabled: true,
      config: { binaryPath: "/opt/custom/claude" },
    });
  });

  it("fills in the detected path when the saved one is blank", () => {
    const existing: ProviderInstanceConfig = {
      driver,
      enabled: false,
      config: { binaryPath: "" },
    };

    expect(
      enabledHarnessInstance({ driver, existing, binaryPath: "/usr/bin/claude" }).config,
    ).toEqual({ binaryPath: "/usr/bin/claude" });
  });

  it("leaves the config untouched when nothing was detected", () => {
    const existing: ProviderInstanceConfig = {
      driver,
      enabled: false,
      config: { homePath: "/home/work" },
    };

    expect(enabledHarnessInstance({ driver, existing, binaryPath: undefined })).toEqual({
      driver,
      enabled: true,
      config: { homePath: "/home/work" },
    });
  });
});

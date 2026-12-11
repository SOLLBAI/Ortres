import { EnvironmentId, ProviderDriverKind, type ProviderInstanceConfig } from "@ortres/contracts";
import { describe, expect, it } from "vite-plus/test";

import {
  chosenExecutableInstance,
  enabledHarnessInstance,
  harnessExecutableState,
  harnessScanOnEnvironmentChange,
  readHiddenHarnesses,
  savedExecutablePath,
  writeHiddenHarnesses,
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

describe("harnessExecutableState", () => {
  it("is ok when the saved path is one the scan found, ignoring case and slashes", () => {
    expect(
      harnessExecutableState({
        savedPath: "C:\\Users\\me\\AppData\\Roaming\\npm\\opencode.cmd",
        scannedPaths: ["c:/users/me/appdata/roaming/npm/opencode.cmd"],
      }),
    ).toBe("ok");
  });

  it("offers the scanned path when the saved one is somewhere else", () => {
    expect(
      harnessExecutableState({
        savedPath: "D:\\old\\kilo.exe",
        scannedPaths: ["C:\\Users\\me\\.kilo\\bin\\kilo.exe"],
      }),
    ).toBe("moved");
  });

  it("is missing when the scan found no program, even if settings say connected", () => {
    expect(harnessExecutableState({ savedPath: "D:\\old\\kilo.exe", scannedPaths: [] })).toBe(
      "missing",
    );
    expect(harnessExecutableState({ savedPath: "kilo", scannedPaths: [] })).toBe("missing");
  });

  it("trusts a bare command on PATH while the scan found the harness", () => {
    expect(harnessExecutableState({ savedPath: "kilo", scannedPaths: ["C:\\bin\\kilo.exe"] })).toBe(
      "ok",
    );
  });
});

describe("savedExecutablePath", () => {
  it("reads a driver's binaryPath or an ACP commandPath", () => {
    expect(
      savedExecutablePath({
        driver: ProviderDriverKind.make("opencode"),
        config: { binaryPath: " C:\\x\\opencode.exe " },
      }),
    ).toBe("C:\\x\\opencode.exe");
    expect(
      savedExecutablePath({
        driver: ProviderDriverKind.make("acpRegistry"),
        config: { commandPath: "C:\\x\\kilo.exe" },
      }),
    ).toBe("C:\\x\\kilo.exe");
    expect(savedExecutablePath(undefined)).toBeUndefined();
  });
});

describe("chosenExecutableInstance", () => {
  it("replaces a saved binary path with the one the user chose", () => {
    const instance = chosenExecutableInstance({
      driver: ProviderDriverKind.make("opencode"),
      existing: { driver: ProviderDriverKind.make("opencode"), config: { binaryPath: "old" } },
      binaryPath: " C:\\new\\opencode.cmd ",
    });
    expect(instance.enabled).toBe(true);
    expect((instance.config as Record<string, unknown>).binaryPath).toBe("C:\\new\\opencode.cmd");
  });
});

describe("hidden harnesses", () => {
  it("round-trips through storage and ignores bad data", () => {
    const store = new Map<string, string>();
    const storage = {
      getItem: (key: string) => store.get(key) ?? null,
      setItem: (key: string, value: string) => void store.set(key, value),
    };
    writeHiddenHarnesses(storage, new Set(["opencode"]));
    expect([...readHiddenHarnesses(storage)]).toEqual(["opencode"]);
    store.set("ortres.settings.hiddenHarnesses", "{bad");
    expect(readHiddenHarnesses(storage).size).toBe(0);
  });
});

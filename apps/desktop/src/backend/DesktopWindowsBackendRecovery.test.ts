import { describe, expect, it } from "vite-plus/test";

import {
  isOrphanedDesktopBackend,
  type WindowsOwnerProcess,
} from "./DesktopWindowsBackendRecovery.ts";

const install = {
  executablePath: "C:\\Users\\me\\AppData\\Local\\Programs\\t3code\\Ortres.exe",
  backendEntryPath:
    "C:\\Users\\me\\AppData\\Local\\Programs\\t3code\\resources\\app.asar.unpacked\\server\\bin.mjs",
};

const backend = (parent: WindowsOwnerProcess["parent"]): WindowsOwnerProcess => ({
  executablePath: "c:\\users\\me\\appdata\\local\\programs\\t3code\\ortres.exe",
  commandLine:
    '"C:\\Users\\me\\AppData\\Local\\Programs\\t3code\\Ortres.exe" --require cache.cjs C:/Users/me/AppData/Local/Programs/t3code/resources/app.asar.unpacked/server/bin.mjs --bootstrap-fd 3',
  createdAt: 2_000,
  parent,
});

// SOLLBAI/Ortres#1043: a backend outlived its desktop and kept the home locked.
describe("isOrphanedDesktopBackend", () => {
  it("claims this install's backend once its desktop is gone", () => {
    expect(isOrphanedDesktopBackend(backend(null), install)).toBe(true);
  });

  it("treats a parent that started after the backend as a reused PID", () => {
    const reused = backend({ executablePath: "C:\\Windows\\explorer.exe", createdAt: 3_000 });
    expect(isOrphanedDesktopBackend(reused, install)).toBe(true);
  });

  it("leaves a backend whose desktop still runs", () => {
    const live = backend({ executablePath: install.executablePath, createdAt: 1_000 });
    expect(isOrphanedDesktopBackend(live, install)).toBe(false);
  });

  it("leaves servers this install did not launch", () => {
    expect(
      isOrphanedDesktopBackend(
        { ...backend(null), executablePath: "C:\\Program Files\\nodejs\\node.exe" },
        install,
      ),
    ).toBe(false);
    expect(
      isOrphanedDesktopBackend(
        { ...backend(null), commandLine: '"C:\\...\\Ortres.exe" --type=renderer' },
        install,
      ),
    ).toBe(false);
    expect(isOrphanedDesktopBackend({ ...backend(null), executablePath: null }, install)).toBe(
      false,
    );
  });
});

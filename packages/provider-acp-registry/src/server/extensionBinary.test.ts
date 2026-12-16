import { describe, expect, it } from "@effect/vitest";

import { updatedExtensionBinaryCandidates } from "./extensionBinary.ts";

describe("updatedExtensionBinaryCandidates", () => {
  // SOLLBAI/Ortres#1042: the editor updated Kilo into a new folder and deleted the saved one.
  it("finds the binary in newer versions of the same extension, newest first", () => {
    const saved =
      "C:\\Users\\me\\.vscode\\extensions\\kilocode.kilo-code-7.8.40-win32-x64\\bin\\kilo.exe";
    const folders = [
      "kilocode.kilo-code-7.9.0-win32-x64",
      "kilocode.kilo-code-7.10.1-win32-x64",
      "kilocode.kilo-code-7.11.0-darwin-arm64",
      "kilocode.kilo-code-extra-8.0.0-win32-x64",
      "ms-python.python-2026.1.0",
    ];
    expect(updatedExtensionBinaryCandidates(saved, () => folders)).toEqual([
      "C:\\Users\\me\\.vscode\\extensions\\kilocode.kilo-code-7.10.1-win32-x64\\bin\\kilo.exe",
      "C:\\Users\\me\\.vscode\\extensions\\kilocode.kilo-code-7.9.0-win32-x64\\bin\\kilo.exe",
    ]);
  });

  it("handles POSIX paths and extensions without a platform suffix", () => {
    expect(
      updatedExtensionBinaryCandidates(
        "/home/me/.cursor/extensions/kilocode.kilo-code-7.8.40/bin/kilo",
        (directory) => {
          expect(directory).toBe("/home/me/.cursor/extensions");
          return ["kilocode.kilo-code-7.9.0", "kilocode.kilo-code-7.9.0-linux-x64"];
        },
      ),
    ).toEqual(["/home/me/.cursor/extensions/kilocode.kilo-code-7.9.0/bin/kilo"]);
  });

  it("leaves commands outside an extension folder alone", () => {
    const read = () => ["kilocode.kilo-code-7.9.0-win32-x64"];
    expect(updatedExtensionBinaryCandidates("C:\\tools\\kilo.exe", read)).toEqual([]);
    expect(updatedExtensionBinaryCandidates("kilo", read)).toEqual([]);
  });
});

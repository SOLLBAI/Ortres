import * as Schema from "effect/Schema";
import { describe, expect, it } from "vite-plus/test";

import { OMP_FLAVOR, OMP_PROVIDER } from "./server.ts";
import { OmpSettings } from "./settings.ts";

const decodeOmpSettings = Schema.decodeSync(OmpSettings);

describe("OMP provider flavor", () => {
  it("runs the omp binary under its own driver kind", () => {
    expect(OMP_PROVIDER).toBe("omp");
    expect(OMP_FLAVOR).toMatchObject({
      driverKind: "omp",
      binaryName: "omp",
      npmPackageName: "@oh-my-pi/pi-coding-agent",
      usageProvider: "omp",
    });
  });
});

describe("OmpSettings", () => {
  it("defaults to disabled with the automatic tool profile", () => {
    const settings = decodeOmpSettings({});
    expect(settings.enabled).toBe(false);
    expect(settings.toolProfile).toBe("auto");
    expect(settings.customModels).toEqual([]);
  });
});

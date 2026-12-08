import { describe, expect, it } from "vite-plus/test";

import { managerSettings } from "./managerPackage";

describe("manager settings", () => {
  it("keeps a member on one session across tasks unless the team asks for a new one each", () => {
    expect(managerSettings({}).newSessionPerTask).toBe(false);
    expect(managerSettings({ newSessionPerTask: true }).newSessionPerTask).toBe(true);
  });
});

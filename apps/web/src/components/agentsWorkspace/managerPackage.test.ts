import { describe, expect, it } from "vite-plus/test";

import { managerSettings, managerWakeDelaySeconds } from "./managerPackage";

describe("manager settings", () => {
  it("keeps a member on one session across tasks unless the team asks for a new one each", () => {
    expect(managerSettings({}).newSessionPerTask).toBe(false);
    expect(managerSettings({ newSessionPerTask: true }).newSessionPerTask).toBe(true);
  });

  it("wakes the manager on each member reply by default, apart from the user's reply delay", () => {
    expect(managerSettings({}).managerWakeDelaySeconds).toBe(0);
    // A team that waits a minute for the user's messages still hears members right away.
    expect(managerWakeDelaySeconds({})).toBe(0);
    expect(managerSettings({ replyDelaySeconds: 60 }).managerWakeDelaySeconds).toBe(0);
    expect(managerWakeDelaySeconds({ managerWakeDelaySeconds: 30 })).toBe(30);
    expect(managerWakeDelaySeconds({ managerWakeDelaySeconds: -5 })).toBe(0);
    expect(managerWakeDelaySeconds({ managerWakeDelaySeconds: Number.NaN })).toBe(0);
  });
});

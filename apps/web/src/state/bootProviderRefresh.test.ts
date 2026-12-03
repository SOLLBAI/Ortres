import { EnvironmentId } from "@t3tools/contracts";
import { beforeEach, describe, expect, it } from "vite-plus/test";

import {
  resetBootProviderRefreshForTest,
  takeBootProviderRefreshTargets,
} from "./bootProviderRefresh";

const PRIMARY = EnvironmentId.make("primary");
const REMOTE = EnvironmentId.make("remote");

function environments(...entries: ReadonlyArray<readonly [EnvironmentId, string]>) {
  return entries.map(([environmentId, phase]) => ({
    environmentId,
    connection: { phase },
  }));
}

describe("takeBootProviderRefreshTargets", () => {
  beforeEach(() => resetBootProviderRefreshForTest());

  it("refreshes each connected environment once per page load", () => {
    expect(
      takeBootProviderRefreshTargets(environments([PRIMARY, "connected"], [REMOTE, "connected"])),
    ).toEqual([PRIMARY, REMOTE]);
    expect(
      takeBootProviderRefreshTargets(environments([PRIMARY, "connected"], [REMOTE, "connected"])),
    ).toEqual([]);
  });

  it("waits for an environment to connect before refreshing it", () => {
    expect(takeBootProviderRefreshTargets(environments([PRIMARY, "connecting"]))).toEqual([]);
    expect(takeBootProviderRefreshTargets(environments([PRIMARY, "connected"]))).toEqual([PRIMARY]);
  });

  it("keeps its single refresh when an environment reconnects", () => {
    expect(takeBootProviderRefreshTargets(environments([PRIMARY, "connected"]))).toEqual([PRIMARY]);
    expect(takeBootProviderRefreshTargets(environments([PRIMARY, "reconnecting"]))).toEqual([]);
    expect(takeBootProviderRefreshTargets(environments([PRIMARY, "connected"]))).toEqual([]);
  });
});

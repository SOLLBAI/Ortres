import {
  DEFAULT_UNIFIED_SETTINGS,
  EnvironmentId,
  type HarnessDiscoveryResult,
} from "@ortres/contracts";
import { AsyncResult } from "effect/reactivity";
import { expect, it, vi } from "vite-plus/test";
import { page } from "vite-plus/test/browser";

import "~/index.css";
import { render } from "../../../test/render";

const mock = vi.hoisted(() => ({ discover: vi.fn() }));

vi.mock(import("@ortres/client-runtime/state/runtime"), async (original) => ({
  ...(await original()),
  runAtomCommand: ((_registry: unknown, _command: unknown, target: unknown) =>
    mock.discover(target)) as never,
}));
vi.mock(import("../../hooks/useSettings"), async (original) => ({
  ...(await original()),
  useEnvironmentSettings: (() => DEFAULT_UNIFIED_SETTINGS) as never,
  usePersistEnvironmentProviderInstanceMutation: (() => vi.fn()) as never,
}));

import { DetectedHarnessesSection } from "./DetectedHarnessesSection";

it("scans the machine when it opens, and again on Rescan", async () => {
  const environmentId = EnvironmentId.make("desktop");
  const result: HarnessDiscoveryResult = {
    harnesses: [
      {
        id: "cline",
        name: "Cline",
        installs: [{ kind: "cli", host: "npm", path: "C:\\npm\\cline.cmd" }],
      },
    ],
    scannedAt: "2026-12-22T00:00:00.000Z",
    scannedRoots: [],
  };
  mock.discover.mockResolvedValue(AsyncResult.success(result));

  await using _screen = await render(
    <DetectedHarnessesSection environmentId={environmentId} canManage acpAllowed />,
  );

  await expect.element(page.getByText("Cline")).toBeVisible();
  expect(mock.discover.mock.calls).toEqual([[{ environmentId, input: { fresh: false } }]]);

  await page.getByRole("button", { name: "Rescan" }).click();
  await vi.waitFor(() =>
    expect(mock.discover).toHaveBeenLastCalledWith({ environmentId, input: { fresh: true } }),
  );
});

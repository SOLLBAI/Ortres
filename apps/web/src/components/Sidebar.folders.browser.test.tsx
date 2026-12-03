import { createMemoryHistory } from "@tanstack/react-router";
import { DEFAULT_CLIENT_SETTINGS } from "@t3tools/contracts/settings";
import type * as Context from "effect/Context";
import { expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import { AppRoot } from "~/AppRoot";
// The thread route loads ChatView lazily; its first transform would eat the test's timeout.
import "~/components/ChatView";
import { __setClientSettingsForTests } from "~/hooks/useSettings";
import { getRouter } from "~/router";
import {
  ENVIRONMENT_ID,
  installFakeEnvironment,
  threadWithHistory,
  type FakeDriver,
} from "../../test/fakeEnvironment";
import { render } from "../../test/render";

// The socket is the only fake layer; see test/appScenarios.renders.tsx.
vi.mock("../../../../packages/client-runtime/src/connection/driver.ts", async (importOriginal) => {
  const [actual, { fakeDriver }, Layer] = await Promise.all([
    importOriginal<{ readonly ConnectionDriver: Context.Key<unknown, FakeDriver> }>(),
    import("../../test/fakeEnvironment"),
    import("effect/Layer"),
  ]);
  return { ...actual, layer: Layer.succeed(actual.ConnectionDriver, fakeDriver) };
});

vi.mock(import("~/rpc/requestLatencyState"), async (original) => ({
  ...(await original()),
  trackRpcRequestSent: () => {},
}));

// regression: #95 a folder never listed settled threads older than the shell's newest page
it("loads a folder's older settled threads a page at a time", async () => {
  await page.viewport(1400, 900);
  const open = threadWithHistory("open", 1);
  const older = Array.from({ length: 27 }, (_, index) => ({
    ...threadWithHistory(`older-${String(index).padStart(2, "0")}`, 1),
    olderSettled: true as const,
  }));
  using _environment = installFakeEnvironment([open, ...older], { countOlderSettled: true });
  // The Settled shelf's open state from the other sidebar mode must not leak into folders.
  localStorage.setItem("t3code:sidebar:done-expanded", "true");
  using _shelf = {
    [Symbol.dispose]: () => localStorage.removeItem("t3code:sidebar:done-expanded"),
  };
  __setClientSettingsForTests({
    ...DEFAULT_CLIENT_SETTINGS,
    boringSidebarEnabled: true,
    onboardingCompletedAt: "2026-01-01T00:00:00.000Z",
  });
  const router = getRouter(
    createMemoryHistory({ initialEntries: [`/${ENVIRONMENT_ID}/${open.id}`] }),
  );
  await router.load();
  await using _app = await render(<AppRoot router={router} />, {
    // AppRoot brings its own router.
    router: false,
  });
  const folder = page.getByRole("button", { name: /^render/ });
  const olderRows = page.getByTestId("sidebar-row-folder").filter({ hasText: "Thread older-" });
  const more = page.getByRole("button", { name: "27 older threads", exact: true });
  // The shift guard drops pointer presses on a row that appeared under 500ms ago; keys pass.
  const press = async (target: typeof folder) => {
    (target.element() as HTMLElement).focus();
    await userEvent.keyboard("{Enter}");
  };
  await expect.element(folder).toHaveAttribute("aria-expanded", "true");
  // Without a bound the poll runs to the test deadline and reports a bare timeout.
  await expect.element(more, { timeout: 5_000 }).toBeVisible();
  expect(olderRows.elements()).toHaveLength(0);
  expect(page.getByRole("button", { name: /^Show \d+ more$/ }).elements()).toHaveLength(0);

  await press(more);
  await expect
    .element(page.getByRole("button", { name: "2 older threads", exact: true }))
    .toBeVisible();
  await expect.element(olderRows.filter({ hasText: "Thread older-24" })).toBeInTheDocument();
  expect(olderRows.elements()).toHaveLength(25);

  // A closed folder offers no older threads; opening it again keeps the loaded page.
  await press(folder);
  await expect
    .element(page.getByRole("button", { name: /older threads$/ }))
    .not.toBeInTheDocument();
  await press(folder);
  await expect
    .element(page.getByRole("button", { name: "2 older threads", exact: true }))
    .toBeVisible();
  await expect.element(olderRows.filter({ hasText: "Thread older-24" })).toBeInTheDocument();
});

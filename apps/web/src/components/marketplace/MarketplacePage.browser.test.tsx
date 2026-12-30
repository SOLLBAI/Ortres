import "~/index.css";
import { expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

vi.mock(import("../../state/environments"), async (original) => ({
  ...(await original()),
  useEnvironments: (() => ({ environments: [] })) as never,
  usePrimaryEnvironmentId: (() => null) as never,
  useEnvironmentProviders: (() => ({})) as never,
}));
vi.mock(import("../../state/entities"), async (original) => ({
  ...(await original()),
  useProjects: (() => []) as never,
}));
vi.mock(import("../../state/use-atom-command"), async (original) => ({
  ...(await original()),
  useAtomCommand: (() => () => Promise.resolve({ _tag: "Success", value: undefined })) as never,
}));
vi.mock(import("../../state/server"), async (original) => {
  const { Atom } = await import("effect/reactivity");
  return {
    ...(await original()),
    serverEnvironment: new Proxy(
      {},
      {
        get: () => ({ permissionAtom: () => Atom.make(false) }),
      },
    ) as never,
  };
});

import { ToastProvider } from "~/components/ui/toast";
import { render } from "../../../test/render";
import { MarketplacePage } from "./MarketplacePage";

it("keeps the filter row visible when nothing matches", async () => {
  await using screen = await render(
    <ToastProvider timeout={0}>
      <MarketplacePage />
    </ToastProvider>,
  );

  await expect.element(screen.getByText("No resources found")).toBeVisible();
  await expect.element(screen.getByRole("combobox")).toBeVisible();
});

it("hides Discover's sort on Installed", async () => {
  const viewport = { width: window.innerWidth, height: window.innerHeight };
  await page.viewport(1280, 900);
  await using _viewport = {
    [Symbol.asyncDispose]: () => page.viewport(viewport.width, viewport.height),
  };
  await using screen = await render(
    <ToastProvider timeout={0}>
      <MarketplacePage />
    </ToastProvider>,
  );

  await expect.element(screen.getByRole("combobox")).toBeVisible();
  await userEvent.click(screen.getByRole("button", { name: /^Installed/ }).first());
  await expect.element(screen.getByRole("heading", { name: "Installed" })).toBeVisible();
  expect(screen.getByRole("combobox").query()).toBeNull();
});

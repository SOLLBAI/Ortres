import { Atom } from "effect/reactivity";
import { listWarmAtoms } from "@t3tools/client-runtime/state/atom-retention";
import { expect, it, vi } from "vite-plus/test";

import { render } from "../../../test/render";
import { appAtomRegistry } from "../../rpc/atomRegistry";
import { WarmDataDiagnostics } from "./WarmDataDiagnostics";

it("lists warm atoms by kind and drops them on request", async () => {
  const page = Atom.make(() => "rows").pipe(
    Atom.setIdleTTL(60_000),
    Atom.withLabel("test-page:rows:/private/path"),
  );
  appAtomRegistry.mount(page)();
  await vi.waitFor(() =>
    expect(listWarmAtoms(appAtomRegistry).map((entry) => entry.label)).toContain(
      "test-page:rows:/private/path",
    ),
  );

  await using screen = await render(<WarmDataDiagnostics />, { router: false });
  await expect.element(screen.getByText("test-page:rows")).toBeInTheDocument();
  expect(screen.container.textContent).not.toContain("/private/path");

  await screen.getByRole("button", { name: "Drop warm data" }).click();
  await expect.element(screen.getByText("No warm data is held.")).toBeInTheDocument();
  expect(appAtomRegistry.getNodes().has(page)).toBe(false);
});

import { expect, it } from "vite-plus/test";

import "~/index.css";

import { render } from "../../../test/render";
import { ComposerSurface } from "./ComposerSurface";

it("paints the composer glass instead of leaving it transparent", async () => {
  await using screen = await render(
    <ComposerSurface.Shell data-testid="shell">
      <ComposerSurface.Host data-testid="host" />
    </ComposerSurface.Shell>,
  );

  const fill = getComputedStyle(screen.getByTestId("shell").element(), "::before");
  expect(fill.backgroundColor).not.toBe("rgba(0, 0, 0, 0)");
});

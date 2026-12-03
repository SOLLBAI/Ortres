import { expect, it } from "vite-plus/test";

import { render } from "../../../test/render";
import { SidebarProvider } from "../ui/sidebar";
import { SidebarChromeHeader } from "./SidebarChrome";

it("shows only the Ortres wordmark in the sidebar header", async () => {
  await using screen = await render(
    <SidebarProvider>
      <SidebarChromeHeader
        isElectron={false}
        newThreadDisabled={false}
        onNewProject={() => {}}
        onNewThread={() => {}}
      />
    </SidebarProvider>,
  );

  const home = screen.container.querySelector('a[aria-label="Ortres home"]');
  expect(home).not.toBeNull();
  expect(home?.textContent).toBe("Ortres");
  expect(home?.querySelector("svg")).toBeNull();
});

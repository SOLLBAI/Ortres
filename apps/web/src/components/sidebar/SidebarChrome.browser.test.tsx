import { expect, it } from "vite-plus/test";

import { render } from "../../../test/render";
import { SidebarProvider } from "../ui/sidebar";
import { SidebarChromeHeader } from "./SidebarChrome";

it("shows the Ortres mark and wordmark in the sidebar header", async () => {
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
  // The mark and the wordmark are pictures; the name stays readable for screen readers.
  expect(home?.querySelectorAll("svg")).toHaveLength(2);
  expect(home?.textContent).toBe("Ortres");
});

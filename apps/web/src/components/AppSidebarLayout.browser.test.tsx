import { page, userEvent } from "vite-plus/test/browser";
import { describe, expect, it, vi } from "vite-plus/test";

import { render } from "../../test/render";

vi.mock(import("../state/server"), async (original) => {
  const actual = await original();
  const { Atom } = await import("effect/reactivity");
  const { compileResolvedKeybindingsConfig } = await import("@ortres/shared/keybindings");
  const keybindings = compileResolvedKeybindingsConfig([
    { key: "mod+b", command: "sidebar.toggle", when: "!terminalFocus" },
  ]);
  return { ...actual, primaryServerKeybindingsAtom: Atom.make(keybindings) };
});
// The thread list needs live environments; the shortcut lives in the shell around it.
vi.mock(import("./Sidebar"), () => ({ default: (() => <div data-thread-list="" />) as never }));

import { AppSidebarLayout } from "./AppSidebarLayout";

// The sidebar stays mounted for the narrow-screen menu. No CSS is loaded here, so the class that
// hides it on a wide window is what can be asserted.
function expectNoThreadSidebar(container: HTMLElement) {
  expect(container.querySelector("[data-thread-list]")).toBeNull();
  expect(container.querySelector("[data-app-sidebar]")!.closest(".md\\:hidden")).not.toBeNull();
}

function expectThreadSidebar(container: HTMLElement) {
  expect(container.querySelector("[data-thread-list]")).not.toBeNull();
  expect(container.querySelector("[data-app-sidebar]")!.closest(".md\\:hidden")).toBeNull();
}

describe("activity rail", () => {
  it("renders its destinations left of the sidebar", async () => {
    await page.viewport(1280, 800);
    await using screen = await render(
      <AppSidebarLayout>
        <div>Content</div>
      </AppSidebarLayout>,
    );

    const rail = screen.container.querySelector("[data-app-rail]")!;
    expect(rail.getAttribute("aria-label")).toBe("Primary navigation");
    const labels = Array.from(rail.querySelectorAll("button")).map((button) =>
      button.getAttribute("aria-label"),
    );
    expect(labels).toEqual(
      expect.arrayContaining(["Threads", "Agents", "Marketplace", "Usage", "Settings"]),
    );
  });

  it("hides the thread sidebar on Marketplace but keeps the activity rail", async () => {
    await page.viewport(1280, 800);
    await using screen = await render(
      <AppSidebarLayout>
        <div>Marketplace content</div>
      </AppSidebarLayout>,
      { router: "/marketplace" },
    );

    expect(screen.container.querySelector("[data-app-rail]")).not.toBeNull();
    expectNoThreadSidebar(screen.container);
    expect(screen.getByText("Marketplace content")).toBeTruthy();
  });

  it("hides the thread sidebar on Pull requests but keeps the activity rail", async () => {
    await page.viewport(1280, 800);
    await using screen = await render(
      <AppSidebarLayout>
        <div>Pull request content</div>
      </AppSidebarLayout>,
      { router: "/pull-requests" },
    );

    expect(screen.container.querySelector("[data-app-rail]")).not.toBeNull();
    expectNoThreadSidebar(screen.container);
    expect(screen.getByText("Pull request content")).toBeTruthy();
  });

  it("removes the sidebar only while Marketplace is the active route", async () => {
    await page.viewport(1280, 800);
    await using screen = await render(
      <AppSidebarLayout>
        <div>Section content</div>
      </AppSidebarLayout>,
    );

    expectThreadSidebar(screen.container);

    await userEvent.click(screen.getByRole("button", { name: "Marketplace" }));
    await vi.waitFor(() => expectNoThreadSidebar(screen.container));
    expect(screen.container.querySelector("[data-app-rail]")).not.toBeNull();

    // The narrow-screen menu in the hidden sidebar has a button of the same name.
    const rail = page.elementLocator(screen.container.querySelector("[data-app-rail]")!);
    await userEvent.click(rail.getByRole("button", { name: "Threads" }));
    await vi.waitFor(() => expectThreadSidebar(screen.container));
  });
});

describe("sidebar toggle shortcut", () => {
  it("leaves the key to a focused terminal when its rule excludes terminalFocus", async () => {
    await page.viewport(1280, 800);
    using _platform = vi.spyOn(navigator, "platform", "get").mockReturnValue("Linux x86_64");
    await using screen = await render(
      <AppSidebarLayout>
        <div data-terminal-owner="drawer">
          <textarea aria-label="Terminal input" />
        </div>
        <button type="button">Outside</button>
      </AppSidebarLayout>,
    );
    const wrapper = screen.container.querySelector('[data-slot="sidebar-wrapper"]')!;

    await userEvent.click(screen.getByRole("textbox", { name: "Terminal input" }));
    await userEvent.keyboard("{Control>}b{/Control}");
    expect(wrapper.getAttribute("data-sidebar-state")).toBe("expanded");

    await userEvent.click(screen.getByRole("button", { name: "Outside" }));
    await userEvent.keyboard("{Control>}b{/Control}");
    await vi.waitFor(() => expect(wrapper.getAttribute("data-sidebar-state")).toBe("collapsed"));
  });
});

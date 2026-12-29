import { expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import "~/index.css";
import { render } from "../../../test/render";
import { SegmentedTabs, StatusPill } from "./WorkspaceChrome";

it("shows a separator between the attention label and the failed count (#866)", async () => {
  await using withCount = await render(<StatusPill status="attention" failedCount={2} />);
  expect(withCount.container.textContent).toBe("Stuck · 2 failed");

  // The sidebar and Team Overview render the pill without a count: label only, no separator.
  await using withoutCount = await render(<StatusPill status="attention" />);
  expect(withoutCount.container.textContent).toBe("Stuck");
});

it("is a button when given onClick so the team chip can take you to the failed members (#956)", async () => {
  const onClick = vi.fn();
  await using screen = await render(
    <StatusPill
      status="attention"
      failedCount={3}
      onClick={onClick}
      ariaLabel="Show failed members"
    />,
  );

  const button = screen.getByRole("button", { name: "Show failed members" });
  expect(button.element().textContent).toBe("Stuck · 3 failed");
  await userEvent.click(button);
  expect(onClick).toHaveBeenCalledTimes(1);
});

it("stays a plain label without onClick", async () => {
  await using screen = await render(<StatusPill status="attention" failedCount={3} />);
  expect(screen.getByRole("button").query()).toBeNull();
});

it("shows full tab labels before badges when the tab group is squeezed", async () => {
  await using screen = await render(
    <div className="w-[280px]">
      <SegmentedTabs
        value="finished"
        onChange={() => undefined}
        tabs={[
          { id: "all", label: "All", badge: 241 },
          { id: "queue", label: "Queue", badge: 0 },
          { id: "active", label: "Active", badge: 8 },
          { id: "finished", label: "Finished", badge: 163 },
        ]}
      />
    </div>,
  );

  for (const label of ["All", "Queue", "Active", "Finished"]) {
    const tab = page.getByRole("tab", { name: new RegExp(label) });
    await expect.element(tab).toBeVisible();
    const span = tab.element().querySelector("span");
    expect(span?.textContent).toBe(label);
    // Not ellipsized: the full label fits the space its span occupies.
    expect(span?.scrollWidth ?? 0).toBeLessThanOrEqual((span?.clientWidth ?? 0) + 1);
    expect(getComputedStyle(span!).whiteSpace).toBe("nowrap");
    expect(span?.className).not.toContain("truncate");
  }
  // The badge is the first thing dropped at this width.
  expect(screen.getByText("163").element()).not.toBeVisible();
  await expect.element(screen.getByRole("tab", { name: /Finished/ })).toBeVisible();
});

it("keeps badges next to full labels when there is room", async () => {
  await using screen = await render(
    <div className="w-[480px]">
      <SegmentedTabs
        value="tasks"
        onChange={() => undefined}
        tabs={[
          { id: "chat", label: "Team Chat" },
          { id: "workflow", label: "Workflow" },
          { id: "tasks", label: "Tasks", badge: 241 },
        ]}
      />
    </div>,
  );

  await expect.element(page.getByRole("tab", { name: /Team Chat/ })).toBeVisible();
  await expect.element(page.getByRole("tab", { name: /Tasks 241/ })).toBeVisible();
  expect(screen.getByText("241").element()).toBeVisible();
});

it("keeps content-sized header tabs visible (#722)", async () => {
  await using _screen = await render(
    <div className="flex h-9 w-[600px] items-center px-2">
      <SegmentedTabs
        className="min-w-0 flex-1"
        fit
        value="chat"
        onChange={() => {}}
        tabs={[
          { id: "chat", label: "Team Chat" },
          { id: "workflow", label: "Workflow" },
          { id: "tasks", label: "Tasks", badge: 3 },
        ]}
      />
    </div>,
  );
  const list = page.getByRole("tablist").element() as HTMLElement;
  // Sized to its labels: wider than nothing, narrower than the strip, with nothing scrolled away.
  expect(list.clientWidth).toBeGreaterThan(150);
  expect(list.clientWidth).toBeLessThan(600);
  expect(list.scrollWidth).toBeLessThanOrEqual(list.clientWidth + 1);
  await expect.element(page.getByRole("tab", { name: "Workflow" })).toBeVisible();
});

it("says the user is awaited, whatever else the team is doing", async () => {
  await using screen = await render(<StatusPill status="running" waitingForYou failedCount={1} />);
  expect(screen.container.textContent).toBe("Waiting for you · 1 failed");
});

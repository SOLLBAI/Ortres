import { describe, expect, it, vi } from "vite-plus/test";
import { userEvent } from "vite-plus/test/browser";

import { render } from "../../../test/render";
import { PullRequestListEmptyState } from "./PullRequestListEmptyState";

function empty(overrides: Partial<Parameters<typeof PullRequestListEmptyState>[0]> = {}) {
  return (
    <PullRequestListEmptyState
      query=""
      filtered
      searching={false}
      hasProjects
      canLoadMore={false}
      loadingMore={false}
      refreshing={false}
      onClearQuery={vi.fn()}
      onLoadMore={vi.fn()}
      onRefresh={vi.fn()}
      {...overrides}
    />
  );
}

describe("pull request list empty state", () => {
  it("shows the repository access state with the scoped project and picker", async () => {
    await using screen = await render(
      empty({
        repositoryAccess: {
          projectId: "project-1",
          projectTitle: "one",
          repository: "acme/one",
        },
        repositoryAccessControl: <button type="button">GitHub repositories</button>,
      }),
    );

    const text = screen.container.textContent ?? "";
    expect(text).toContain("Repository access required");
    expect(text).toContain("acme/one");
    expect(text).toContain("one");
    expect(text).not.toContain("Nothing under these filters");
    await expect.element(screen.getByRole("button", { name: "GitHub repositories" })).toBeVisible();
  });

  it("keeps the filtered empty copy when access is not the reason", async () => {
    await using screen = await render(empty());

    const text = screen.container.textContent ?? "";
    expect(text).toContain("Nothing under these filters");
    expect(text).not.toContain("Repository access required");
  });

  it("holds the skeleton while the list is still loading", async () => {
    await using screen = await render(empty({ loading: true, refreshing: true }));

    const text = screen.container.textContent ?? "";
    expect(text).not.toContain("Nothing under these filters");
    expect(text).not.toContain("Checking...");
    await expect.element(screen.getByRole("status")).toBeVisible();
  });

  it("names the active filters and clears them in one click", async () => {
    const onClearFilters = vi.fn();
    await using screen = await render(
      empty({ activeFilters: ["Closed", "Mine", "Nexus"], onClearFilters }),
    );

    expect(screen.container.textContent ?? "").toContain("Showing: Closed · Mine · Nexus");
    await userEvent.click(screen.getByRole("button", { name: "Clear filters" }));

    expect(onClearFilters).toHaveBeenCalledTimes(1);
  });

  it("says the host rows were filtered out and offers to show all", async () => {
    const onClearFilters = vi.fn();
    await using screen = await render(empty({ locallyFiltered: true, onClearFilters }));

    expect(screen.container.textContent ?? "").toContain(
      "The hosts returned pull requests, but none match these filters.",
    );
    await userEvent.click(screen.getByRole("button", { name: "Show all pull requests" }));

    expect(onClearFilters).toHaveBeenCalledTimes(1);
  });
});

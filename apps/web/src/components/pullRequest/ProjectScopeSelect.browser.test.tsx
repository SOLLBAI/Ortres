import type { EnvironmentId, ProjectId } from "@t3tools/contracts";
import { expect, it, vi } from "vite-plus/test";
import { userEvent } from "vite-plus/test/browser";

import "~/index.css";

import { render } from "../../../test/render";
import { ProjectScopeSelect } from "./ProjectScopeSelect";
import type { ProjectScopeOption } from "./projectScope";

const environmentId = "env-1" as EnvironmentId;
const projectId = (id: string) => id as ProjectId;
const options: ProjectScopeOption[] = [
  { environmentId, projectId: projectId("alpha"), title: "Alpha", environmentLabel: "Local" },
  { environmentId, projectId: projectId("beta"), title: "Beta", environmentLabel: "Remote" },
];

it("leads with the current project and reports the chosen one", async () => {
  const onSelect = vi.fn();
  await using screen = await render(
    <ProjectScopeSelect
      options={options}
      current={{ environmentId, projectId: projectId("beta") }}
      onSelect={onSelect}
    />,
  );

  await userEvent.click(screen.getByRole("button", { name: "Project: Beta" }));

  const items = [...document.querySelectorAll('[role="menuitemradio"]')];
  expect(items[0]?.textContent).toContain("All projects");
  expect(items[0]?.getAttribute("aria-checked")).toBe("false");
  expect(items[1]?.textContent).toContain("Beta");
  expect(items[1]?.getAttribute("aria-checked")).toBe("true");
  expect(items[2]?.textContent).toContain("Alpha");

  await userEvent.click(screen.getByRole("menuitemradio", { name: /Alpha/ }));
  expect(onSelect).toHaveBeenCalledWith({ environmentId, projectId: "alpha" });
});

it("offers all projects first, checked when no project is scoped, and reports clearing the scope", async () => {
  const onSelect = vi.fn();
  await using screen = await render(
    <ProjectScopeSelect options={options} current={null} onSelect={onSelect} />,
  );

  await userEvent.click(screen.getByRole("button", { name: "Project: All projects" }));

  const items = [...document.querySelectorAll('[role="menuitemradio"]')];
  expect(items[0]?.textContent).toContain("All projects");
  expect(items[0]?.getAttribute("aria-checked")).toBe("true");
  expect(items.slice(1).map((item) => item.getAttribute("aria-checked"))).toEqual([
    "false",
    "false",
  ]);

  await userEvent.click(screen.getByRole("menuitemradio", { name: /Beta/ }));
  expect(onSelect).toHaveBeenLastCalledWith({ environmentId, projectId: "beta" });
});

it("clears the scope when all projects is chosen", async () => {
  const onSelect = vi.fn();
  await using screen = await render(
    <ProjectScopeSelect
      options={options}
      current={{ environmentId, projectId: projectId("alpha") }}
      onSelect={onSelect}
    />,
  );

  await userEvent.click(screen.getByRole("button", { name: "Project: Alpha" }));
  await userEvent.click(screen.getByRole("menuitemradio", { name: "All projects" }));

  expect(onSelect).toHaveBeenCalledExactlyOnceWith(null);
});

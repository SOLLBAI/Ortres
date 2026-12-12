import { expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import "~/index.css";

import { render } from "../../../test/render";
import { ProjectPickerMenu, type ProjectChoice } from "./ProjectPickerMenu";

const choices: ReadonlyArray<ProjectChoice> = [
  { key: "environment-1:one", title: "One", subtitle: "/workspace/one" },
  { key: "environment-1:two", title: "Two", subtitle: "/workspace/two" },
];

it("offers adding a new project at the end of the picker", async () => {
  const onSelect = vi.fn();
  const onAddProject = vi.fn();
  await using _screen = await render(
    <ProjectPickerMenu
      choices={choices}
      selectedKey="environment-1:one"
      onSelect={onSelect}
      onAddProject={onAddProject}
    />,
  );

  await userEvent.click(page.getByRole("button", { name: "Change project" }));
  await userEvent.click(page.getByRole("menuitem", { name: "Add Project…" }));

  expect(onAddProject).toHaveBeenCalledTimes(1);
  expect(onSelect).not.toHaveBeenCalled();
});

it("shows the picker for a single project when a folder can be added", async () => {
  await using _screen = await render(
    <ProjectPickerMenu
      choices={[choices[0]!]}
      selectedKey="environment-1:one"
      onSelect={() => {}}
      onAddProject={() => {}}
    />,
  );

  await expect.element(page.getByRole("button", { name: "Change project" })).toBeVisible();
});

it("stays hidden for a single project without add", async () => {
  await using _screen = await render(
    <ProjectPickerMenu
      choices={[choices[0]!]}
      selectedKey="environment-1:one"
      onSelect={() => {}}
    />,
  );

  await expect
    .element(page.getByRole("button", { name: "Change project" }))
    .not.toBeInTheDocument();
});

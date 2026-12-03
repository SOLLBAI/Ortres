import { useGT } from "gt-react";
import { FolderIcon } from "lucide-react";

import { Button } from "../ui/button";
import { Menu, MenuPopup, MenuRadioGroup, MenuRadioItem, MenuTrigger } from "../ui/menu";
import type { ProjectScopeOption, ProjectScopeSelection } from "./projectScope";

const ALL_PROJECTS_VALUE = "all-projects";

function scopeKey(selection: ProjectScopeSelection): string {
  return `${selection.environmentId}:${selection.projectId}`;
}

/**
 * The project dropdown beside the list search. Choosing a project scopes the page to it and
 * "All projects" leads the menu to clear it, then the current project.
 */
export function ProjectScopeSelect({
  options,
  current,
  onSelect,
}: {
  options: ReadonlyArray<ProjectScopeOption>;
  current: ProjectScopeSelection | null;
  onSelect: (selection: ProjectScopeSelection | null) => void;
}) {
  const gt = useGT();
  if (options.length === 0) return null;
  const currentOption =
    current === null ? undefined : options.find((option) => scopeKey(option) === scopeKey(current));
  const ordered =
    currentOption === undefined
      ? options
      : [currentOption, ...options.filter((option) => option !== currentOption)];
  const triggerLabel = currentOption?.title ?? gt("All projects");

  return (
    <Menu>
      <MenuTrigger
        aria-label={gt("Project: {name}", { name: triggerLabel })}
        render={<Button variant="outline" />}
      >
        <FolderIcon aria-hidden className="size-3.5" />
        <span className="max-w-40 truncate">{triggerLabel}</span>
      </MenuTrigger>
      <MenuPopup align="start">
        <MenuRadioGroup
          value={current === null ? ALL_PROJECTS_VALUE : scopeKey(current)}
          onValueChange={(next) => {
            if (next === ALL_PROJECTS_VALUE) {
              onSelect(null);
              return;
            }
            const option = options.find((candidate) => scopeKey(candidate) === next);
            if (option !== undefined) {
              onSelect({ environmentId: option.environmentId, projectId: option.projectId });
            }
          }}
        >
          <MenuRadioItem value={ALL_PROJECTS_VALUE}>
            <span className="min-w-0 flex-1 truncate">{gt("All projects")}</span>
          </MenuRadioItem>
          {ordered.map((option) => (
            <MenuRadioItem key={scopeKey(option)} value={scopeKey(option)}>
              <span className="min-w-0 flex-1 truncate">{option.title}</span>
              <span className="ms-auto text-xs text-muted-foreground">
                {option.environmentLabel}
              </span>
            </MenuRadioItem>
          ))}
        </MenuRadioGroup>
      </MenuPopup>
    </Menu>
  );
}

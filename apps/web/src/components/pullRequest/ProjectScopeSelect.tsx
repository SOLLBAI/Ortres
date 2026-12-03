import { useGT } from "gt-react";
import { FolderIcon } from "lucide-react";

import { Button } from "../ui/button";
import { Menu, MenuPopup, MenuRadioGroup, MenuRadioItem, MenuTrigger } from "../ui/menu";
import type { ProjectScopeOption, ProjectScopeSelection } from "./projectScope";

function scopeKey(selection: ProjectScopeSelection): string {
  return `${selection.environmentId}:${selection.projectId}`;
}

/**
 * The project dropdown beside the list search. Choosing a project scopes the page to it; the
 * current project leads the menu so it is always the first thing the reader sees.
 */
export function ProjectScopeSelect({
  options,
  current,
  onSelect,
}: {
  options: ReadonlyArray<ProjectScopeOption>;
  current: ProjectScopeSelection | null;
  onSelect: (selection: ProjectScopeSelection) => void;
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
          value={current === null ? undefined : scopeKey(current)}
          onValueChange={(next) => {
            const option = options.find((candidate) => scopeKey(candidate) === next);
            if (option !== undefined) {
              onSelect({ environmentId: option.environmentId, projectId: option.projectId });
            }
          }}
        >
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

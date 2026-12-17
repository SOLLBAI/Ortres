import { useGT } from "gt-react";
import { CheckIcon, ChevronDownIcon, FolderIcon, PlusIcon } from "lucide-react";

import { Button } from "../ui/button";
import { Menu, MenuItem, MenuItemLabel, MenuPopup, MenuSeparator, MenuTrigger } from "../ui/menu";

export interface ProjectChoice {
  readonly key: string;
  readonly title: string;
  readonly subtitle: string;
}

/**
 * The folder a team works in, under the composer beside manager mode. Picking another folder
 * moves the team there; a lone agent's chat only shows its folder.
 */
export function ProjectPickerMenu({
  choices,
  selectedKey,
  onSelect,
  onAddProject,
  side = "top",
  disabled = false,
}: {
  choices?: ReadonlyArray<ProjectChoice> | undefined;
  selectedKey?: string | undefined;
  onSelect?: ((key: string) => void) | undefined;
  /** Adds a folder that is not a project yet; a team picks it and moves there. */
  onAddProject?: (() => void) | undefined;
  /** Where the menu opens: above the composer, below the list header. */
  side?: "top" | "bottom" | undefined;
  disabled?: boolean;
}) {
  const gt = useGT();
  if (choices === undefined || selectedKey === undefined || onSelect === undefined) {
    return null;
  }
  if (choices.length <= 1 && onAddProject === undefined) {
    return null;
  }
  return (
    <Menu>
      <MenuTrigger
        aria-label={gt("Change project")}
        disabled={disabled}
        render={<Button size="xs" variant="ghost" />}
      >
        <span className="flex min-w-0 max-w-40 items-center gap-1">
          <FolderIcon className="size-3 shrink-0 opacity-60" />
          <span className="truncate">
            {choices.find((choice) => choice.key === selectedKey)?.title ?? gt("No project")}
          </span>
          <ChevronDownIcon className="size-3 shrink-0 opacity-60" />
        </span>
      </MenuTrigger>
      <MenuPopup align="start" side={side} className="w-64">
        {choices.map((choice) => (
          <MenuItem key={choice.key} onClick={() => onSelect(choice.key)}>
            <FolderIcon className="size-3.5" />
            <span className="grid min-w-0 flex-1 text-left">
              <MenuItemLabel>{choice.title}</MenuItemLabel>
              <span className="truncate text-3xs text-muted-foreground">{choice.subtitle}</span>
            </span>
            {choice.key === selectedKey ? <CheckIcon className="size-3.5" /> : null}
          </MenuItem>
        ))}
        {onAddProject === undefined ? null : (
          <>
            <MenuSeparator />
            <MenuItem onClick={onAddProject}>
              <PlusIcon className="size-3.5" />
              <MenuItemLabel>{gt("Add Project…")}</MenuItemLabel>
            </MenuItem>
          </>
        )}
      </MenuPopup>
    </Menu>
  );
}

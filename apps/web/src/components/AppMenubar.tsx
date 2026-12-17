import { useAtomValue } from "@effect/atom-react";
import { useNavigate, useParams } from "@tanstack/react-router";
import { SearchIcon } from "lucide-react";
import { useGT } from "gt-react";
import type { ReactNode } from "react";

import { openCommandPalette } from "../commandPaletteBus";
import { isElectron } from "../env";
import { cn, isMacPlatform } from "../lib/utils";
import { shortcutLabelForCommand } from "../keybindings";
import { primaryServerKeybindingsAtom } from "../state/server";
import { OrtresMark } from "./OrtresMark";
import { Menu, MenuItem, MenuPopup, MenuSeparator, MenuShortcut, MenuTrigger } from "./ui/menu";
import { useSidebar } from "./ui/sidebar";

const ZOOM_MIN = 0.5;
const ZOOM_MAX = 2;
const ZOOM_STEP = 0.1;

// Menubar zoom lives outside React so repeated clicks accumulate from the last value.
let currentZoom = 1;

function applyZoom(next: number) {
  currentZoom = Math.min(ZOOM_MAX, Math.max(ZOOM_MIN, Math.round(next * 10) / 10));
  document.documentElement.style.setProperty("zoom", String(currentZoom));
}

type EditCommand = "undo" | "redo" | "cut" | "copy" | "paste" | "selectAll";

function runEditCommand(command: EditCommand) {
  try {
    document.execCommand(command);
  } catch {
    // Some clipboard verbs are refused outside a user gesture; nothing to do.
  }
}

type TerminalMenuAction = "new" | "toggle" | "split" | "split-vertical";

// ChatView owns the terminal sessions and listens for this event.
function dispatchTerminal(action: TerminalMenuAction) {
  window.dispatchEvent(new CustomEvent("t3:menubar-terminal", { detail: action }));
}

function MenubarButton({ children }: { children: ReactNode }) {
  return (
    <MenuTrigger
      render={
        <button
          type="button"
          className="[-webkit-app-region:no-drag] inline-flex h-7 shrink-0 items-center rounded-md px-2 font-medium text-muted-foreground text-xs outline-hidden transition-colors hover:bg-accent hover:text-accent-foreground focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring"
        />
      }
    >
      {children}
    </MenuTrigger>
  );
}

export function AppMenubar() {
  const gt = useGT();
  const navigate = useNavigate();
  const params = useParams({ strict: false }) as { threadId?: string; draftId?: string };
  const hasThread = typeof params.threadId === "string" || typeof params.draftId === "string";
  const keybindings = useAtomValue(primaryServerKeybindingsAtom);
  const { toggleSidebar } = useSidebar();
  const isMac = isMacPlatform(navigator.platform);
  const mod = isMac ? "\u2318" : "Ctrl";

  const paletteShortcut =
    shortcutLabelForCommand(keybindings, "commandPalette.toggle") ?? `${mod}K`;
  const sidebarShortcut = shortcutLabelForCommand(keybindings, "sidebar.toggle");
  const terminalToggleShortcut = shortcutLabelForCommand(keybindings, "terminal.toggle");
  const terminalNewShortcut = shortcutLabelForCommand(keybindings, "terminal.new");

  return (
    <div
      // The top bar is the window's title bar: holding it anywhere but a control moves the window,
      // and a double click maximizes it. The right inset keeps clear of the native window buttons.
      className={cn(
        "relative flex h-10 shrink-0 items-center gap-0.5 border-b border-border bg-background px-2 text-foreground",
        isElectron && "drag-region wco:pr-(--workspace-native-controls-inset)",
      )}
      data-app-menubar=""
    >
      <div className="flex items-center pe-2">
        <OrtresMark aria-label={"Ortres"} className="size-7 rounded-md" />
      </div>
      <nav
        aria-label={gt("Main menu")}
        // Navigation stays clickable while a custom scheme edit owns the page: moving to another
        // page is how the user reaches the page they want to edit.

        data-custom-edit-nav=""
        className="flex min-w-0 items-center gap-0.5 overflow-x-auto"
      >
        <Menu>
          <MenubarButton>{gt("File")}</MenubarButton>
          <MenuPopup align="start" sideOffset={4} className="w-56">
            <MenuItem onClick={() => void navigate({ to: "/new" })}>{gt("New Thread")}</MenuItem>
            <MenuItem onClick={() => openCommandPalette({ open: "add-project" })}>
              {gt("Add Project…")}
            </MenuItem>
            <MenuSeparator />
            <MenuItem onClick={() => void navigate({ to: "/settings" })}>
              {gt("Settings…")}
              <MenuShortcut>{`${mod},`}</MenuShortcut>
            </MenuItem>
            <MenuSeparator />
            <MenuItem onClick={() => window.close()}>{gt("Close Window")}</MenuItem>
          </MenuPopup>
        </Menu>

        <Menu>
          <MenubarButton>{gt("Edit")}</MenubarButton>
          <MenuPopup align="start" sideOffset={4} className="w-56">
            <MenuItem onClick={() => runEditCommand("undo")}>
              {gt("Undo")}
              <MenuShortcut>{`${mod}Z`}</MenuShortcut>
            </MenuItem>
            <MenuItem onClick={() => runEditCommand("redo")}>
              {gt("Redo")}
              <MenuShortcut>{`${mod}\u21e7Z`}</MenuShortcut>
            </MenuItem>
            <MenuSeparator />
            <MenuItem onClick={() => runEditCommand("cut")}>
              {gt("Cut")}
              <MenuShortcut>{`${mod}X`}</MenuShortcut>
            </MenuItem>
            <MenuItem onClick={() => runEditCommand("copy")}>
              {gt("Copy")}
              <MenuShortcut>{`${mod}C`}</MenuShortcut>
            </MenuItem>
            <MenuItem onClick={() => runEditCommand("paste")}>
              {gt("Paste")}
              <MenuShortcut>{`${mod}V`}</MenuShortcut>
            </MenuItem>
            <MenuItem onClick={() => runEditCommand("selectAll")}>
              {gt("Select All")}
              <MenuShortcut>{`${mod}A`}</MenuShortcut>
            </MenuItem>
          </MenuPopup>
        </Menu>

        <Menu>
          <MenubarButton>{gt("View")}</MenubarButton>
          <MenuPopup align="start" sideOffset={4} className="w-60">
            <MenuItem onClick={() => toggleSidebar()}>
              {gt("Toggle Sidebar")}
              {sidebarShortcut ? <MenuShortcut>{sidebarShortcut}</MenuShortcut> : null}
            </MenuItem>
            <MenuItem onClick={() => openCommandPalette()}>
              {gt("Command Palette…")}
              <MenuShortcut>{paletteShortcut}</MenuShortcut>
            </MenuItem>
            <MenuSeparator />
            <MenuItem onClick={() => window.location.reload()}>
              {gt("Reload")}
              <MenuShortcut>{`${mod}R`}</MenuShortcut>
            </MenuItem>
            <MenuSeparator />
            <MenuItem onClick={() => applyZoom(currentZoom + ZOOM_STEP)}>
              {gt("Zoom In")}
              <MenuShortcut>{`${mod}+`}</MenuShortcut>
            </MenuItem>
            <MenuItem onClick={() => applyZoom(currentZoom - ZOOM_STEP)}>
              {gt("Zoom Out")}
              <MenuShortcut>{`${mod}-`}</MenuShortcut>
            </MenuItem>
            <MenuItem onClick={() => applyZoom(1)}>
              {gt("Actual Size")}
              <MenuShortcut>{`${mod}0`}</MenuShortcut>
            </MenuItem>
          </MenuPopup>
        </Menu>

        <Menu>
          <MenubarButton>{gt("Terminal")}</MenubarButton>
          <MenuPopup align="start" sideOffset={4} className="w-60">
            <MenuItem disabled={!hasThread} onClick={() => dispatchTerminal("new")}>
              {gt("New Terminal")}
              {terminalNewShortcut ? <MenuShortcut>{terminalNewShortcut}</MenuShortcut> : null}
            </MenuItem>
            <MenuItem disabled={!hasThread} onClick={() => dispatchTerminal("toggle")}>
              {gt("Toggle Terminal")}
              {terminalToggleShortcut ? (
                <MenuShortcut>{terminalToggleShortcut}</MenuShortcut>
              ) : null}
            </MenuItem>
            <MenuSeparator />
            <MenuItem disabled={!hasThread} onClick={() => dispatchTerminal("split")}>
              {gt("Split Terminal")}
            </MenuItem>
            <MenuItem disabled={!hasThread} onClick={() => dispatchTerminal("split-vertical")}>
              {gt("Split Terminal Vertically")}
            </MenuItem>
          </MenuPopup>
        </Menu>

        <Menu>
          <MenubarButton>{gt("Help")}</MenubarButton>
          <MenuPopup align="start" sideOffset={4} className="w-56">
            <MenuItem onClick={() => openCommandPalette()}>
              {gt("Command Palette")}
              <MenuShortcut>{paletteShortcut}</MenuShortcut>
            </MenuItem>
            <MenuItem onClick={() => void navigate({ to: "/settings" })}>
              {gt("Keyboard Shortcuts")}
            </MenuItem>
          </MenuPopup>
        </Menu>
      </nav>
      <button
        type="button"
        aria-label={gt("Search")}
        onClick={() => openCommandPalette()}
        className={cn(
          "group absolute top-1/2 left-1/2 flex h-7 w-48 -translate-x-1/2 -translate-y-1/2 items-center gap-2 rounded-xl border border-foreground/20 bg-popover px-2 text-muted-foreground text-xs outline-hidden transition-[color,background-color,border-color,box-shadow] sm:w-64 lg:w-96",
          "hover:border-ring hover:ring-2 hover:ring-ring/20 hover:text-foreground",
          "focus-visible:border-ring focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring",
        )}
      >
        <SearchIcon className="size-3.5 shrink-0" />
        <span className="truncate">{gt("Search")}</span>
        <kbd className="ms-auto hidden shrink-0 rounded border border-foreground/20 px-1 font-sans text-3xs text-muted-foreground transition-colors group-hover:border-ring/50 group-hover:text-foreground sm:inline">
          {paletteShortcut}
        </kbd>
      </button>
    </div>
  );
}

import { useEffect, useRef, useState, type ChangeEvent } from "react";
import { T, useGT, useMessages } from "gt-react";
import { CheckIcon, XIcon } from "lucide-react";
import { useLocation, useRouter } from "@tanstack/react-router";

import { backgroundFileKind } from "../lib/backgroundFile";
import { CUSTOM_SCHEME_PAGES, customSchemePageTo, normalizeRouteScope } from "../customSchemePages";
import { useCustomSchemeEditStore } from "../customSchemeEditStore";
import { useActiveSchemeId } from "../hooks/useActiveScheme";
import {
  removeHtmlBackground,
  saveHtmlBackground,
  setHtmlBackgroundOpacity,
  useHtmlBackground,
} from "../htmlBackgroundStore";
import { refreshTheme, useRenderedAppearance } from "../hooks/useTheme";
import {
  buildElementSelector,
  GLOBAL_SCOPE,
  getElementOverrides,
  transparencyPercentOf,
  removeElementOverride,
  resetElementOverrides,
  setElementOverride,
  type ElementOverrideScope,
} from "../themeElementOverrides";
import {
  getThemeDefinition,
  type ThemeAppearance,
  type ThemeColorRole,
  type ThemeDefinition,
} from "../themePalette";
import { getThemeEffects, setThemeEffects } from "../themeEffectsStore";
import { inspectThemePaintTargetsAtElement } from "./settings/themeInspector";
import { getThemeRoleLabel } from "./settings/ThemeColorPicker";
import {
  AlertDialog,
  AlertDialogClose,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogPopup,
  AlertDialogTitle,
} from "./ui/alert-dialog";
import { Button } from "./ui/button";
import { Switch } from "./ui/switch";
import { toastManager } from "./ui/toast";

type EditMenu = Readonly<{
  x: number;
  y: number;
  textSelector: string;
  textRole: ThemeColorRole;
  panelSelector: string;
  /** The panel paints through ::before, so its color must be set there too. */
  panelPseudo: boolean;
  /** HTML backgrounds belong to the app backdrop, not to panels like the sidebar or composer. */
  allowHtmlBackground: boolean;
  /** The app or chat header: only transparency is editable, so text and fill stay standard. */
  headerOnly: boolean;
  /** The activity rail beside the sidebar; like the header, only transparency is editable. */
  railOnly: boolean;
  /** The element whose border the Border row recolors, when the panel has one. */
  borderSelector: string | null;
  panelRole: ThemeColorRole;
  /**
   * Page this edit is scoped to. Shared chrome (the rail, menubar, sidebar chrome header, and the
   * sidebar itself) paints on every page, so those stay global; anything else belongs to the page
   * being edited.
   */
  scope: ElementOverrideScope;
}>;

const MENU_WIDTH = 256;
const MENU_HEIGHT = 360;
const MAX_BACKGROUND_BYTES = 40 * 1024 * 1024;

function readAsDataUrl(file: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => {
      if (typeof reader.result === "string") resolve(reader.result);
      else reject(new Error("The file did not contain data."));
    };
    reader.onerror = () => reject(reader.error ?? new Error("The file could not be read."));
    reader.readAsDataURL(file);
  });
}

function colorInputValue(value: string | undefined): string {
  return value !== undefined && /^#[0-9a-f]{6}/i.test(value)
    ? value.slice(0, 7).toLowerCase()
    : "#000000";
}

function isPaintedColor(value: string): boolean {
  if (!value || value === "transparent") return false;
  // Computed colors end with their alpha when it is not 1: "rgba(0, 0, 0, 0)" or "... / 0)".
  const alpha = /[,/]\s*([\d.]+%?)\s*\)$/.exec(value)?.[1];
  if (alpha === undefined) return true;
  const amount = alpha.endsWith("%") ? Number.parseFloat(alpha) / 100 : Number.parseFloat(alpha);
  return amount > 0.02;
}

/**
 * The element whose paint is actually visible behind the clicked point: the nearest ancestor with
 * its own background, or one that paints through a ::before layer (the composer's glass).
 */
function findPaintedPanel(start: Element): { element: Element; pseudo: boolean } | null {
  for (
    let node: Element | null = start;
    node !== null && node !== document.body && node !== document.documentElement;
    node = node.parentElement
  ) {
    if (node.closest("[data-custom-edit-ui]")) return null;
    const style = getComputedStyle(node);
    if (isPaintedColor(style.backgroundColor)) return { element: node, pseudo: false };
    const before = getComputedStyle(node, "::before");
    if (
      before.content !== "none" &&
      before.position === "absolute" &&
      isPaintedColor(before.backgroundColor)
    ) {
      return { element: node, pseudo: true };
    }
  }
  return null;
}

/** The nearest element (self or a few levels up) that draws a visible border. */
function findBorderedElement(start: Element): Element | null {
  let node: Element | null = start;
  for (let depth = 0; node !== null && depth < 6; depth += 1, node = node.parentElement) {
    if (node === document.body || node === document.documentElement) return null;
    const style = getComputedStyle(node);
    const widths = [
      [style.borderTopWidth, style.borderTopStyle],
      [style.borderRightWidth, style.borderRightStyle],
      [style.borderBottomWidth, style.borderBottomStyle],
      [style.borderLeftWidth, style.borderLeftStyle],
    ];
    if (widths.some(([width, kind]) => Number.parseFloat(width ?? "0") > 0 && kind !== "none")) {
      return node;
    }
  }
  return null;
}

function rgbToHex(value: string): string | undefined {
  const match = /rgba?\(\s*(\d+)[,\s]+(\d+)[,\s]+(\d+)/.exec(value);
  if (!match) return undefined;
  return `#${match
    .slice(1, 4)
    .map((part) => Number(part).toString(16).padStart(2, "0"))
    .join("")}`;
}

/** Background blur is stored in px (0-24) by the theme effects; the menu shows it as 0-100%. */
const MAX_BACKGROUND_BLUR_PX = 24;

function colorsForAppearance(
  theme: ThemeDefinition,
  appearance: ThemeAppearance,
): ThemeDefinition["colors"] {
  return theme.variants?.[appearance] ?? theme.colors;
}

export function CustomSchemeEditor() {
  const gt = useGT();
  const messages = useMessages();
  const session = useCustomSchemeEditStore((store) => store.session);
  const endSession = useCustomSchemeEditStore((store) => store.end);
  const cancel = useCustomSchemeEditStore((store) => store.cancel);
  const setRouteScope = useCustomSchemeEditStore((store) => store.setRouteScope);
  const router = useRouter();
  const [confirmCancelOpen, setConfirmCancelOpen] = useState(false);
  // Settings is hidden while editing so the whole app is visible; this is where to go back to.
  const returnToRef = useRef<string | null>(null);
  const sessionRouteScope = session?.routeScope ?? null;
  const pathname = useLocation({ select: (location) => location.pathname });
  // Settings is hidden while editing so the whole app is visible; this is where to go back to.
  // The edit starts on the page the user picked, not always the chat home.
  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- starting an edit session leaves the settings page
  useEffect(() => {
    if (sessionRouteScope === null) return;
    const { pathname, href } = router.state.location;
    if (!pathname.startsWith("/settings")) return;
    returnToRef.current = href;
    void router.navigate({ to: customSchemePageTo(sessionRouteScope) });
  }, [sessionRouteScope, router]);

  // The edited page follows the route: navigating with the rail or sidebar keeps the session open
  // and moves the scope, so an edit made after navigating lands on the page now showing.
  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- the edited page follows the current route
  useEffect(() => {
    if (sessionRouteScope === null) return;
    // Settings is left by the effect above; it is never the page being edited.
    if (pathname.startsWith("/settings")) return;
    const scope = normalizeRouteScope(pathname);
    if (scope !== sessionRouteScope) setRouteScope(scope);
  }, [sessionRouteScope, pathname, setRouteScope]);

  const returnToSettings = () => {
    const returnTo = returnToRef.current;
    returnToRef.current = null;
    if (returnTo !== null) router.history.push(returnTo);
  };

  const end = () => {
    setConfirmCancelOpen(false);
    endSession();
    returnToSettings();
  };
  const appearance = useRenderedAppearance();
  const activeSchemeId = useActiveSchemeId();
  const [menu, setMenu] = useState<EditMenu | null>(null);
  const [menuTextColor, setMenuTextColor] = useState("#000000");
  const [menuPanelColor, setMenuPanelColor] = useState("#000000");
  /** Panel menu: how see-through the panel is. Backdrop menu: how blurred the app background is. */
  const [blur, setBlur] = useState(0);
  const [menuBorderColor, setMenuBorderColor] = useState("#000000");
  const [menuBorderEnabled, setMenuBorderEnabled] = useState(true);
  const [htmlReading, setHtmlReading] = useState(false);
  const menuRef = useRef<HTMLDivElement | null>(null);
  const htmlFileRef = useRef<HTMLInputElement | null>(null);
  const htmlBackground = useHtmlBackground(session?.themeId ?? null);

  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- choosing another scheme leaves in-place editing
  useEffect(() => {
    if (session && activeSchemeId !== session.themeId) endSession();
  }, [activeSchemeId, session, endSession]);

  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- the document needs to know while in-place editing owns right-click
  useEffect(() => {
    if (!session) return;
    const root = document.documentElement;
    root.dataset.customizing = "true";
    return () => {
      delete root.dataset.customizing;
    };
  }, [session]);

  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- right-click opens the in-place color menu
  useEffect(() => {
    if (!session) return;
    const onContextMenu = (event: MouseEvent) => {
      const target = event.target;
      if (!(target instanceof Element)) return;
      if (target.closest("[data-custom-edit-ui]")) return;
      event.preventDefault();
      const targets = inspectThemePaintTargetsAtElement(target);
      const menubar = target.closest("[data-app-menubar]");
      const chatHeader = target.closest("[data-chat-header]");
      const rail = target.closest("[data-app-rail]");
      const appHeader = menubar ?? chatHeader ?? rail;
      const railOnly = rail !== null;
      const chromeHeader = target.closest("[data-sidebar-chrome-header]");
      const headerOnly = appHeader !== null;
      // Chrome the app draws on every page stays global. The sidebar and composer belong to the
      // chat page like any other panel, so they follow the current route like the rest of the page.
      const scope: ElementOverrideScope =
        menubar !== null || rail !== null || chromeHeader !== null
          ? GLOBAL_SCOPE
          : (sessionRouteScope ?? GLOBAL_SCOPE);
      let textSelector: string;
      let panelSelector: string;
      let textRole: ThemeColorRole;
      let panelRole: ThemeColorRole;
      let panelPseudo = false;
      if (appHeader) {
        // The header keeps its standard text and fill; only transparency and its edge are editable.
        const headerSelector = buildElementSelector(appHeader);
        textSelector = headerSelector;
        panelSelector = headerSelector;
        textRole = "text";
        panelRole = "canvas";
      } else if (chromeHeader) {
        // The sidebar brand, environment pill and sidebar toggles share one editable header band.
        const headerSelector = buildElementSelector(chromeHeader);
        textSelector = `${headerSelector} *`;
        panelSelector = headerSelector;
        textRole = targets.foreground?.role ?? "sidebarForeground";
        panelRole = "sidebar";
      } else {
        textSelector = buildElementSelector(target);
        const painted = findPaintedPanel(target);
        panelSelector = buildElementSelector(
          painted?.element ?? targets.background?.element ?? target,
        );
        panelPseudo = painted?.pseudo ?? false;
        textRole = targets.foreground?.role ?? "text";
        panelRole = targets.background?.role ?? "canvas";
      }
      const overrides = getElementOverrides(session.themeId, scope);
      const definition = getThemeDefinition(session.themeId);
      const colors = definition ? colorsForAppearance(definition, appearance) : null;
      const textOverride = overrides.find(
        (entry) => entry.selector === textSelector && entry.property === "color",
      );
      const panelOverride = overrides.find(
        (entry) => entry.selector === panelSelector && entry.property === "background-color",
      );
      setMenuTextColor(colorInputValue(textOverride?.value ?? colors?.[textRole]));
      if (appHeader) {
        // Header transparency pins the fill it already paints, so the alpha starts from that.
        setMenuPanelColor(
          colorInputValue(
            panelOverride?.value ??
              rgbToHex(getComputedStyle(appHeader).backgroundColor) ??
              colors?.[panelRole],
          ),
        );
      } else {
        setMenuPanelColor(colorInputValue(panelOverride?.value ?? colors?.[panelRole]));
      }
      const allowHtmlBackground =
        !headerOnly &&
        !panelPseudo &&
        target.closest(
          "[data-app-sidebar], [data-chat-composer-form], [data-sidebar-chrome-header]",
        ) === null;
      setBlur(
        allowHtmlBackground
          ? Math.round(
              ((getThemeEffects(session.themeId)?.blur ?? 0) / MAX_BACKGROUND_BLUR_PX) * 100,
            )
          : transparencyPercentOf(
              overrides.find(
                (entry) => entry.selector === panelSelector && entry.property === "backdrop-filter",
              )?.value,
            ),
      );
      // The sidebar's edge lives on its outer container, and the composer draws its outline with
      // an ::after ring, so neither is found by walking up from the click; anchor them directly.
      const sidebarContainer = target
        .closest("[data-app-sidebar]")
        ?.closest('[data-slot="sidebar-container"], [data-app-sidebar]');
      const composerShell = target.closest('[data-slot="composer-shell"]');
      // The menubar and rail draw their own edge; the chat header has no divider to recolor.
      const borderElement = allowHtmlBackground
        ? null
        : (composerShell ??
          sidebarContainer ??
          rail ??
          menubar ??
          (chatHeader ? null : findBorderedElement(target)));
      const borderSelector = composerShell
        ? '[data-slot="composer-shell"]'
        : sidebarContainer
          ? "[data-app-sidebar]"
          : rail
            ? "[data-app-rail]"
            : menubar
              ? "[data-app-menubar]"
              : borderElement
                ? buildElementSelector(borderElement)
                : null;
      if (borderElement && borderSelector) {
        const borderOverride = overrides.find(
          (entry) => entry.selector === borderSelector && entry.property === "border-color",
        );
        // The composer draws its ring on the host's ::after layer, not on the shell itself.
        const composerHost = composerShell?.querySelector('[data-slot="composer-host"]');
        const style = getComputedStyle(
          composerShell ? (composerHost ?? borderElement) : borderElement,
          composerShell ? "::after" : undefined,
        );
        const drawn = [
          style.borderRightColor,
          style.borderLeftColor,
          style.borderTopColor,
          style.borderBottomColor,
        ].find(isPaintedColor);
        const storedBorder = borderOverride?.value;
        const fallbackBorder = drawn ? rgbToHex(drawn) : undefined;
        setMenuBorderColor(
          colorInputValue(
            storedBorder !== undefined && storedBorder !== "transparent"
              ? storedBorder
              : fallbackBorder,
          ),
        );
        setMenuBorderEnabled(borderOverride?.value !== "transparent");
      } else {
        setMenuBorderEnabled(true);
      }
      setMenu({
        allowHtmlBackground,
        borderSelector,
        headerOnly,
        railOnly,
        x: event.clientX,
        y: event.clientY,
        textSelector,
        textRole,
        panelSelector,
        panelPseudo,
        panelRole,
        scope,
      });
    };
    // While editing, only the editor's own UI takes clicks: any other left click (buttons, links,
    // the composer) would start real actions and leave the app stuck in edit mode.
    const isEditorUi = (event: Event) =>
      event.target instanceof Element && event.target.closest("[data-custom-edit-ui]") !== null;
    // Only controls that would start a real action are blocked; plain panels and text stay
    // clickable so a left click anywhere can still dismiss the color menu.
    // Navigation regions are exempt: moving to another page while editing is a way to reach the
    // page you want to edit, not an action that starts work, so those clicks go through.
    const isActionTarget = (event: Event) =>
      event.target instanceof Element &&
      event.target.closest("[data-custom-edit-nav]") === null &&
      event.target.closest(
        // Inputs and the composer are blocked too: typing would start real actions mid-edit.
        "button, a[href], input, select, textarea, label, summary, [contenteditable='true'], " +
          "[role='button'], [role='link'], [role='menuitem'], [role='tab'], [role='option'], " +
          "[role='checkbox'], [role='switch'], [role='treeitem'], [data-slot='sidebar-menu-button']",
      ) !== null;
    const onPointerDown = (event: MouseEvent) => {
      if (isEditorUi(event)) return;
      // Close on pointerdown: blocking it suppresses the mousedown that follows.
      if (event.button !== 2) setMenu(null);
      if (event.button === 2 || !isActionTarget(event)) return;
      event.preventDefault();
      event.stopPropagation();
    };
    const onClickBlock = (event: MouseEvent) => {
      if (isEditorUi(event) || event.button === 2 || !isActionTarget(event)) return;
      event.preventDefault();
      event.stopPropagation();
    };
    const blockedEvents = ["pointerdown", "mousedown"] as const;
    const blockedClicks = ["click", "dblclick", "auxclick", "pointerup", "mouseup"] as const;
    const isTextEntry = (target: EventTarget | null) =>
      target instanceof Element &&
      target.closest("[data-custom-edit-ui]") === null &&
      target.closest("input, textarea, select, [contenteditable='true']") !== null;
    // Something may already have focus when editing starts; drop it so nothing takes keystrokes.
    if (isTextEntry(document.activeElement)) (document.activeElement as HTMLElement).blur();
    const onTypeBlock = (event: Event) => {
      if (event instanceof KeyboardEvent && event.key === "Escape") return;
      if (!isTextEntry(event.target)) return;
      event.preventDefault();
      event.stopPropagation();
    };
    const blockedTyping = ["keydown", "keypress", "beforeinput", "paste", "drop"] as const;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      if (menu !== null) {
        setMenu(null);
        return;
      }
      setConfirmCancelOpen(true);
    };
    document.addEventListener("contextmenu", onContextMenu, true);
    for (const type of blockedEvents) window.addEventListener(type, onPointerDown, true);
    for (const type of blockedClicks) window.addEventListener(type, onClickBlock, true);
    window.addEventListener("keydown", onKeyDown);
    for (const type of blockedTyping) window.addEventListener(type, onTypeBlock, true);
    return () => {
      for (const type of blockedTyping) window.removeEventListener(type, onTypeBlock, true);
      document.removeEventListener("contextmenu", onContextMenu, true);
      for (const type of blockedEvents) window.removeEventListener(type, onPointerDown, true);
      for (const type of blockedClicks) window.removeEventListener(type, onClickBlock, true);
      window.removeEventListener("keydown", onKeyDown);
    };
  }, [session, menu, appearance, sessionRouteScope]);

  if (session === null) return null;

  const applyTextColor = (value: string) => {
    if (menu === null) return;
    setMenuTextColor(value);
    setElementOverride(session.themeId, menu.textSelector, "color", value, menu.scope);
    refreshTheme();
  };

  const applyPanelColor = (value: string) => {
    if (menu === null) return;
    setMenuPanelColor(value);
    setElementOverride(session.themeId, menu.panelSelector, "background-color", value, menu.scope);
    if (menu.panelPseudo) {
      setElementOverride(
        session.themeId,
        `${menu.panelSelector}::before`,
        "background-color",
        value,
        menu.scope,
      );
    }
    refreshTheme();
  };

  const resetElement = () => {
    if (menu === null) return;
    resetElementOverrides(session.themeId, menu.textSelector, menu.scope);
    resetElementOverrides(session.themeId, menu.panelSelector, menu.scope);
    resetElementOverrides(session.themeId, `${menu.panelSelector}::before`, menu.scope);
    if (menu.borderSelector) {
      removeElementOverride(session.themeId, menu.borderSelector, "border-color", menu.scope);
      setMenuBorderEnabled(true);
    }
    if (!menu.allowHtmlBackground) setBlur(0);
    const definition = getThemeDefinition(session.themeId);
    const colors = definition ? colorsForAppearance(definition, appearance) : null;
    setMenuTextColor(colorInputValue(colors?.[menu.textRole]));
    setMenuPanelColor(colorInputValue(colors?.[menu.panelRole]));
    refreshTheme();
  };

  const applyBorderColor = (value: string) => {
    if (menu === null || menu.borderSelector === null) return;
    setMenuBorderColor(value);
    setMenuBorderEnabled(true);
    setElementOverride(session.themeId, menu.borderSelector, "border-color", value, menu.scope);
    refreshTheme();
  };

  /** Turning the border off keeps the panel in border mode but paints its edge transparent. */
  const setBorderEnabled = (enabled: boolean) => {
    if (menu === null || menu.borderSelector === null) return;
    setMenuBorderEnabled(enabled);
    setElementOverride(
      session.themeId,
      menu.borderSelector,
      "border-color",
      enabled ? menuBorderColor : "transparent",
      menu.scope,
    );
    refreshTheme();
  };

  /** Panels: 100% makes the panel's fill fully see-through; what is behind shows as is. */
  const updateTransparency = (next: number) => {
    if (menu === null) return;
    setBlur(next);
    if (next > 0) {
      setElementOverride(
        session.themeId,
        menu.panelSelector,
        "backdrop-filter",
        `${next}%`,
        menu.scope,
      );
      // Transparency fades the panel's fill, so pin its current color as that fill.
      const hasFill = getElementOverrides(session.themeId, menu.scope).some(
        (entry) => entry.selector === menu.panelSelector && entry.property === "background-color",
      );
      if (!hasFill) {
        setElementOverride(
          session.themeId,
          menu.panelSelector,
          "background-color",
          menuPanelColor,
          menu.scope,
        );
        if (menu.panelPseudo) {
          setElementOverride(
            session.themeId,
            `${menu.panelSelector}::before`,
            "background-color",
            menuPanelColor,
            menu.scope,
          );
        }
      }
    } else {
      removeElementOverride(session.themeId, menu.panelSelector, "backdrop-filter", menu.scope);
    }
    refreshTheme();
  };

  /** App background: blurs the HTML background and gradient behind every panel. */
  const updateBackgroundBlur = (next: number) => {
    setBlur(next);
    const current = getThemeEffects(session.themeId);
    const px = Math.round((next / 100) * MAX_BACKGROUND_BLUR_PX);
    setThemeEffects(session.themeId, {
      ...(current?.gradient ? { gradient: current.gradient } : {}),
      ...(px ? { blur: px } : {}),
    });
    refreshTheme();
  };

  const cancelSession = () => {
    setConfirmCancelOpen(false);
    setMenu(null);
    cancel();
    refreshTheme();
    returnToSettings();
  };

  const importHtmlBackground = async (event: ChangeEvent<HTMLInputElement>) => {
    const file = event.currentTarget.files?.[0];
    event.currentTarget.value = "";
    if (file === undefined) return;
    const kind = backgroundFileKind(file);
    if (kind === null) {
      toastManager.add({
        type: "error",
        title: gt("Could not read file"),
        description: gt("Choose an HTML or image file."),
      });
      return;
    }
    if (file.size >= MAX_BACKGROUND_BYTES) {
      toastManager.add({
        type: "error",
        title: gt("File is too large"),
        description: gt("Choose an HTML or image file smaller than 40 MB."),
      });
      return;
    }
    setHtmlReading(true);
    try {
      const source = kind === "image" ? await readAsDataUrl(file) : await file.text();
      saveHtmlBackground(session.themeId, { html: source, kind, name: file.name });
    } catch {
      toastManager.add({
        type: "error",
        title: gt("Could not read file"),
        description: gt("Try another file."),
      });
    } finally {
      setHtmlReading(false);
    }
  };

  const left = Math.max(8, Math.min(menu?.x ?? 0, window.innerWidth - MENU_WIDTH - 8));
  const top = Math.max(8, Math.min(menu?.y ?? 0, window.innerHeight - MENU_HEIGHT - 8));

  return (
    <>
      <div
        className="fixed bottom-4 left-1/2 z-[120] flex -translate-x-1/2 flex-col items-center gap-2 rounded-xl border border-border/70 bg-popover/95 p-2 text-popover-foreground text-xs shadow-lg backdrop-blur"
        data-custom-edit-ui=""
      >
        <div className="flex flex-wrap items-center justify-center gap-2">
          <span className="font-medium">{gt("Customizing {label}", { label: session.label })}</span>
          <span className="hidden text-muted-foreground sm:inline">
            <T>Right-click a panel or text to change it</T>
          </span>
          <Button size="xs" variant="ghost" onClick={() => setConfirmCancelOpen(true)}>
            <XIcon />
            <T>Cancel</T>
          </Button>
          <Button size="xs" variant="secondary" onClick={end}>
            <CheckIcon />
            <T>Done</T>
          </Button>
        </div>
        {/* Switching pages from here keeps the session open, so the page being edited moves too. */}
        <div className="flex flex-wrap items-center justify-center gap-1">
          <span className="text-2xs text-muted-foreground">
            <T>Editing page</T>
          </span>
          {CUSTOM_SCHEME_PAGES.map((page) => (
            <Button
              key={page.id}
              size="xs"
              variant={page.scope === session.routeScope ? "secondary" : "ghost"}
              onClick={() => void router.navigate({ to: page.to })}
            >
              {page.label}
            </Button>
          ))}
        </div>
      </div>

      <AlertDialog open={confirmCancelOpen} onOpenChange={setConfirmCancelOpen}>
        <AlertDialogPopup data-custom-edit-ui="">
          <AlertDialogHeader>
            <AlertDialogTitle>
              <T>Discard your changes?</T>
            </AlertDialogTitle>
            <AlertDialogDescription>
              <T>
                Are you sure you want to cancel? Your changes to this color scheme have not been
                saved and will be lost.
              </T>
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogClose render={<Button variant="outline" />}>
              <T>Keep editing</T>
            </AlertDialogClose>
            <Button variant="destructive" onClick={cancelSession}>
              <T>Discard changes</T>
            </Button>
          </AlertDialogFooter>
        </AlertDialogPopup>
      </AlertDialog>

      {menu === null ? null : (
        <div
          ref={menuRef}
          aria-label={gt("Edit colors")}
          className="fixed z-[121] w-64 space-y-2 rounded-xl border border-border/70 bg-popover p-3 text-popover-foreground shadow-xl"
          data-custom-edit-ui=""
          role="dialog"
          style={{ left, top }}
        >
          {menu.headerOnly ? null : (
            <>
              <ColorRow
                color={menuTextColor}
                hint={getThemeRoleLabel(menu.textRole, messages)}
                label={gt("Text")}
                onChange={applyTextColor}
              />
              <ColorRow
                color={menuPanelColor}
                hint={getThemeRoleLabel(menu.panelRole, messages)}
                label={gt("Background")}
                onChange={applyPanelColor}
              />
            </>
          )}
          {menu.borderSelector === null ? null : (
            <div className="flex items-center justify-between gap-2 text-xs">
              <span className="flex min-w-0 flex-col">
                <span className="truncate">
                  <T>Border</T>
                </span>
                <span className="truncate text-2xs text-muted-foreground">
                  <T>Panel edge</T>
                </span>
              </span>
              <span className="flex shrink-0 items-center gap-2">
                <input
                  type="color"
                  aria-label={gt("Border color")}
                  className="h-7 w-10 cursor-pointer rounded border border-border bg-transparent p-0 disabled:cursor-default disabled:opacity-40"
                  disabled={!menuBorderEnabled}
                  value={menuBorderColor}
                  onChange={(event) => applyBorderColor(event.currentTarget.value)}
                />
                <Switch
                  aria-label={gt("Show border")}
                  checked={menuBorderEnabled}
                  onCheckedChange={setBorderEnabled}
                />
              </span>
            </div>
          )}
          <div className="flex items-center gap-2 border-t border-border/70 pt-2">
            <span className="min-w-12 text-xs text-muted-foreground">
              {menu.railOnly ? (
                <T>Rail transparency</T>
              ) : menu.headerOnly ? (
                <T>Header transparency</T>
              ) : menu.allowHtmlBackground ? (
                <T>Background blur</T>
              ) : (
                <T>Transparency</T>
              )}
            </span>
            <input
              type="range"
              min={0}
              max={100}
              step={5}
              value={blur}
              aria-label={
                menu.railOnly
                  ? gt("Rail transparency")
                  : menu.headerOnly
                    ? gt("Header transparency")
                    : menu.allowHtmlBackground
                      ? gt("Background blur")
                      : gt("Transparency")
              }
              className="settings-slider min-w-0 flex-1"
              onChange={(event) =>
                menu.allowHtmlBackground
                  ? updateBackgroundBlur(Number(event.currentTarget.value))
                  : updateTransparency(Number(event.currentTarget.value))
              }
            />
            <output className="min-w-8 text-right font-mono text-xs tabular-nums">{blur}%</output>
          </div>
          {menu.allowHtmlBackground ? (
            <div className="space-y-1 border-t border-border/70 pt-2">
              <div className="flex items-center justify-between gap-2">
                <span className="text-xs text-muted-foreground">
                  <T>Background file</T>
                </span>
                <div className="flex items-center gap-1">
                  {htmlBackground === null ? null : (
                    <Button
                      size="xs"
                      variant="ghost"
                      onClick={() => removeHtmlBackground(session.themeId)}
                    >
                      <T>Remove</T>
                    </Button>
                  )}
                  <Button
                    size="xs"
                    variant="ghost"
                    disabled={htmlReading}
                    onClick={() => htmlFileRef.current?.click()}
                  >
                    {htmlBackground === null ? <T>Choose file</T> : <T>Change</T>}
                  </Button>
                </div>
              </div>
              {htmlBackground === null ? null : (
                <>
                  <p className="truncate text-2xs text-muted-foreground">{htmlBackground.name}</p>
                  <label className="flex items-center gap-2 text-2xs text-muted-foreground">
                    <T>Opacity</T>
                    <input
                      type="range"
                      min={10}
                      max={100}
                      step={5}
                      value={Math.round(htmlBackground.opacity * 100)}
                      aria-label={gt("Background opacity")}
                      className="settings-slider min-w-0 flex-1"
                      onChange={(event) =>
                        setHtmlBackgroundOpacity(
                          session.themeId,
                          Number(event.currentTarget.value) / 100,
                        )
                      }
                    />
                    <output className="min-w-8 text-right font-mono tabular-nums">
                      {Math.round(htmlBackground.opacity * 100)}%
                    </output>
                  </label>
                </>
              )}
              <input
                ref={htmlFileRef}
                type="file"
                accept=".html,.htm,text/html,image/*"
                className="sr-only"
                onChange={(event) => void importHtmlBackground(event)}
              />
            </div>
          ) : null}
          <div className="flex items-center justify-between gap-2">
            <p className="text-2xs text-muted-foreground">
              <T>Only this element changes.</T>
            </p>
            <Button size="xs" variant="ghost" onClick={resetElement}>
              <T>Reset</T>
            </Button>
          </div>
        </div>
      )}
    </>
  );
}

function ColorRow({
  color,
  hint,
  label,
  onChange,
}: {
  color: string;
  hint: string;
  label: string;
  onChange: (value: string) => void;
}) {
  return (
    <label className="flex items-center justify-between gap-2 text-xs">
      <span className="flex min-w-0 flex-col">
        <span className="truncate">{label}</span>
        <span className="truncate text-2xs text-muted-foreground">{hint}</span>
      </span>
      <input
        type="color"
        aria-label={label}
        className="h-7 w-10 shrink-0 cursor-pointer rounded border border-border bg-transparent p-0"
        value={color}
        onChange={(event) => onChange(event.currentTarget.value)}
      />
    </label>
  );
}

import { useEffect, useRef, useState, type ChangeEvent } from "react";
import { T, useGT, useMessages } from "gt-react";
import { CheckIcon, XIcon } from "lucide-react";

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
  getElementOverrides,
  resetElementOverrides,
  setElementOverride,
} from "../themeElementOverrides";
import { getThemeEffects, setThemeEffects } from "../themeEffectsStore";
import {
  getThemeDefinition,
  type ThemeAppearance,
  type ThemeColorRole,
  type ThemeDefinition,
} from "../themePalette";
import { inspectThemePaintTargetsAtElement } from "./settings/themeInspector";
import { getThemeRoleLabel } from "./settings/ThemeColorPicker";
import { Button } from "./ui/button";
import { toastManager } from "./ui/toast";

type EditMenu = Readonly<{
  x: number;
  y: number;
  textSelector: string;
  textRole: ThemeColorRole;
  panelSelector: string;
  panelRole: ThemeColorRole;
}>;

const MENU_WIDTH = 256;
const MENU_HEIGHT = 360;
const MAX_HTML_BYTES = 25 * 1024 * 1024;

function colorInputValue(value: string | undefined): string {
  return value !== undefined && /^#[0-9a-f]{6}/i.test(value)
    ? value.slice(0, 7).toLowerCase()
    : "#000000";
}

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
  const end = useCustomSchemeEditStore((store) => store.end);
  const cancel = useCustomSchemeEditStore((store) => store.cancel);
  const appearance = useRenderedAppearance();
  const activeSchemeId = useActiveSchemeId();
  const [menu, setMenu] = useState<EditMenu | null>(null);
  const [menuTextColor, setMenuTextColor] = useState("#000000");
  const [menuPanelColor, setMenuPanelColor] = useState("#000000");
  const [blur, setBlur] = useState(0);
  const [htmlReading, setHtmlReading] = useState(false);
  const menuRef = useRef<HTMLDivElement | null>(null);
  const htmlFileRef = useRef<HTMLInputElement | null>(null);
  const htmlBackground = useHtmlBackground(session?.themeId ?? null);

  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- choosing another scheme leaves in-place editing
  useEffect(() => {
    if (session && activeSchemeId !== session.themeId) end();
  }, [activeSchemeId, session, end]);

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
      if (target.closest("input, textarea, [contenteditable='true']")) return;
      event.preventDefault();
      if (target.closest("[data-app-menubar], [data-chat-header]")) {
        setMenu(null);
        return;
      }
      const targets = inspectThemePaintTargetsAtElement(target);
      const chromeHeader = target.closest("[data-sidebar-chrome-header]");
      let textSelector: string;
      let panelSelector: string;
      let textRole: ThemeColorRole;
      let panelRole: ThemeColorRole;
      if (chromeHeader) {
        // The sidebar brand, environment pill and sidebar toggles share one editable header band.
        const headerSelector = buildElementSelector(chromeHeader);
        textSelector = `${headerSelector} *`;
        panelSelector = headerSelector;
        textRole = targets.foreground?.role ?? "sidebarForeground";
        panelRole = "sidebar";
      } else {
        textSelector = buildElementSelector(target);
        panelSelector = buildElementSelector(targets.background?.element ?? target);
        textRole = targets.foreground?.role ?? "text";
        panelRole = targets.background?.role ?? "canvas";
      }
      const overrides = getElementOverrides(session.themeId);
      const definition = getThemeDefinition(session.themeId);
      const colors = definition ? colorsForAppearance(definition, appearance) : null;
      const textOverride = overrides.find(
        (entry) => entry.selector === textSelector && entry.property === "color",
      );
      const panelOverride = overrides.find(
        (entry) => entry.selector === panelSelector && entry.property === "background-color",
      );
      setMenuTextColor(colorInputValue(textOverride?.value ?? colors?.[textRole]));
      setMenuPanelColor(colorInputValue(panelOverride?.value ?? colors?.[panelRole]));
      setBlur(getThemeEffects(session.themeId)?.blur ?? 0);
      setMenu({
        x: event.clientX,
        y: event.clientY,
        textSelector,
        textRole,
        panelSelector,
        panelRole,
      });
    };
    const onPointerDown = (event: MouseEvent) => {
      if (menuRef.current === null) return;
      if (event.target instanceof Node && menuRef.current.contains(event.target)) return;
      setMenu(null);
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      if (menu !== null) {
        setMenu(null);
        return;
      }
      end();
    };
    document.addEventListener("contextmenu", onContextMenu, true);
    document.addEventListener("mousedown", onPointerDown, true);
    window.addEventListener("keydown", onKeyDown);
    return () => {
      document.removeEventListener("contextmenu", onContextMenu, true);
      document.removeEventListener("mousedown", onPointerDown, true);
      window.removeEventListener("keydown", onKeyDown);
    };
  }, [session, menu, end, appearance]);

  if (session === null) return null;

  const applyTextColor = (value: string) => {
    if (menu === null) return;
    setMenuTextColor(value);
    setElementOverride(session.themeId, menu.textSelector, "color", value);
    refreshTheme();
  };

  const applyPanelColor = (value: string) => {
    if (menu === null) return;
    setMenuPanelColor(value);
    setElementOverride(session.themeId, menu.panelSelector, "background-color", value);
    refreshTheme();
  };

  const resetElement = () => {
    if (menu === null) return;
    resetElementOverrides(session.themeId, menu.textSelector);
    resetElementOverrides(session.themeId, menu.panelSelector);
    const definition = getThemeDefinition(session.themeId);
    const colors = definition ? colorsForAppearance(definition, appearance) : null;
    setMenuTextColor(colorInputValue(colors?.[menu.textRole]));
    setMenuPanelColor(colorInputValue(colors?.[menu.panelRole]));
    refreshTheme();
  };

  const updateBlur = (next: number) => {
    setBlur(next);
    const current = getThemeEffects(session.themeId);
    setThemeEffects(session.themeId, {
      ...(current?.gradient ? { gradient: current.gradient } : {}),
      ...(next ? { blur: next } : {}),
    });
    refreshTheme();
  };

  const cancelSession = () => {
    cancel();
    refreshTheme();
  };

  const importHtmlBackground = async (event: ChangeEvent<HTMLInputElement>) => {
    const file = event.currentTarget.files?.[0];
    event.currentTarget.value = "";
    if (file === undefined) return;
    if (file.size > MAX_HTML_BYTES) {
      toastManager.add({
        type: "error",
        title: gt("File is too large"),
        description: gt("Choose an HTML file smaller than 25 MB."),
      });
      return;
    }
    setHtmlReading(true);
    try {
      const html = await file.text();
      saveHtmlBackground(session.themeId, { html, name: file.name });
    } catch {
      toastManager.add({
        type: "error",
        title: gt("Could not read file"),
        description: gt("Try another HTML file."),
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
        className="fixed bottom-4 left-1/2 z-[120] flex -translate-x-1/2 items-center gap-2 rounded-full border border-border/70 bg-popover/95 px-3 py-1.5 text-popover-foreground text-xs shadow-lg backdrop-blur"
        data-custom-edit-ui=""
      >
        <span className="font-medium">{gt("Customizing {label}", { label: session.label })}</span>
        <span className="hidden text-muted-foreground sm:inline">
          <T>Right-click a panel or text to change it</T>
        </span>
        <Button size="xs" variant="ghost" onClick={cancelSession}>
          <XIcon />
          <T>Cancel</T>
        </Button>
        <Button size="xs" variant="secondary" onClick={end}>
          <CheckIcon />
          <T>Done</T>
        </Button>
      </div>

      {menu === null ? null : (
        <div
          ref={menuRef}
          aria-label={gt("Edit colors")}
          className="fixed z-[121] w-64 space-y-2 rounded-xl border border-border/70 bg-popover p-3 text-popover-foreground shadow-xl"
          data-custom-edit-ui=""
          role="dialog"
          style={{ left, top }}
        >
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
          <div className="flex items-center gap-2 border-t border-border/70 pt-2">
            <span className="min-w-12 text-xs text-muted-foreground">
              <T>Blur</T>
            </span>
            <input
              type="range"
              min={0}
              max={24}
              step={1}
              value={blur}
              aria-label={gt("Background blur")}
              className="settings-slider min-w-0 flex-1"
              onChange={(event) => updateBlur(Number(event.currentTarget.value))}
            />
            <output className="min-w-8 text-right font-mono text-xs tabular-nums">{blur}px</output>
          </div>
          <div className="space-y-1 border-t border-border/70 pt-2">
            <div className="flex items-center justify-between gap-2">
              <span className="text-xs text-muted-foreground">
                <T>HTML background</T>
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
              accept=".html,.htm,text/html"
              className="sr-only"
              onChange={(event) => void importHtmlBackground(event)}
            />
          </div>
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

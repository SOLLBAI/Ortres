import { useEffect, useRef, useState, useSyncExternalStore } from "react";
import { T, useGT, useMessages } from "gt-react";
import { CheckIcon } from "lucide-react";

import { useCustomSchemeEditStore } from "../customSchemeEditStore";
import { refreshTheme, useRenderedAppearance } from "../hooks/useTheme";
import { getThemeEffects, setThemeEffects } from "../themeEffectsStore";
import {
  getThemeDefinition,
  subscribeToCustomThemes,
  updateCustomTheme,
  type ThemeAppearance,
  type ThemeColorRole,
  type ThemeDefinition,
} from "../themePalette";
import { inspectThemePaintRolesAtElement } from "./settings/themeInspector";
import { getThemeRoleLabel } from "./settings/ThemeColorPicker";
import { Button } from "./ui/button";

type EditMenu = Readonly<{
  x: number;
  y: number;
  backgroundRole: ThemeColorRole;
  textRole: ThemeColorRole;
}>;

const MENU_WIDTH = 256;
const MENU_HEIGHT = 218;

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
  const appearance = useRenderedAppearance();
  const theme = useSyncExternalStore(
    subscribeToCustomThemes,
    () => (session ? (getThemeDefinition(session.themeId) ?? null) : null),
    () => null,
  );
  const [menu, setMenu] = useState<EditMenu | null>(null);
  const [blur, setBlur] = useState(0);
  const menuRef = useRef<HTMLDivElement | null>(null);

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
      const roles = inspectThemePaintRolesAtElement(target);
      setMenu({
        x: event.clientX,
        y: event.clientY,
        backgroundRole: roles.background ?? "canvas",
        textRole: roles.foreground ?? "text",
      });
      setBlur(getThemeEffects(session.themeId)?.blur ?? 0);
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
  }, [session, menu, end]);

  if (session === null) return null;

  const colors = theme ? colorsForAppearance(theme, appearance) : null;

  const updateColor = (role: ThemeColorRole, value: string) => {
    const current = getThemeDefinition(session.themeId);
    if (!current) return;
    const variant = appearance !== current.appearance ? current.variants?.[appearance] : undefined;
    updateCustomTheme(
      variant
        ? {
            ...current,
            variants: {
              ...current.variants,
              [appearance]: { ...variant, [role]: value },
            },
          }
        : { ...current, colors: { ...current.colors, [role]: value } },
    );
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
        <Button size="xs" variant="secondary" onClick={end}>
          <CheckIcon />
          <T>Done</T>
        </Button>
      </div>

      {menu === null || colors === null ? null : (
        <div
          ref={menuRef}
          aria-label={gt("Edit colors")}
          className="fixed z-[121] w-64 space-y-2 rounded-xl border border-border/70 bg-popover p-3 text-popover-foreground shadow-xl"
          data-custom-edit-menu=""
          data-custom-edit-ui=""
          role="dialog"
          style={{ left, top }}
        >
          <ColorRow
            color={colorInputValue(colors[menu.backgroundRole])}
            label={getThemeRoleLabel(menu.backgroundRole, messages)}
            onChange={(value) => updateColor(menu.backgroundRole, value)}
          />
          <ColorRow
            color={colorInputValue(colors[menu.textRole])}
            label={getThemeRoleLabel(menu.textRole, messages)}
            onChange={(value) => updateColor(menu.textRole, value)}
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
          <p className="text-2xs text-muted-foreground">
            <T>Saved to this color scheme.</T>
          </p>
        </div>
      )}
    </>
  );
}

function ColorRow({
  color,
  label,
  onChange,
}: {
  color: string;
  label: string;
  onChange: (value: string) => void;
}) {
  return (
    <label className="flex items-center justify-between gap-2 text-xs">
      <span className="min-w-0 truncate text-muted-foreground">{label}</span>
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

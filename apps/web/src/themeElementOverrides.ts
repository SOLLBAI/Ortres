/**
 * Per-element color overrides for the in-place custom scheme editor. A right-click edit applies to
 * the one element it targets, so a text or a panel can differ from the rest of its theme role.
 * Rules are stored per scheme and appended to the theme CSS, so they survive reloads.
 */

/**
 * "backdrop-filter" is a historical storage key: it now holds the panel's transparency (0–100%).
 * Blurring belongs to the app background (theme effects), not to individual panels.
 */
export type ElementOverrideProperty =
  | "color"
  | "background-color"
  | "border-color"
  | "backdrop-filter";

/**
 * Which page an override belongs to. `"global"` paints on every page; a route path
 * (for example `"/marketplace"`) paints only while that page is showing.
 *
 * Saves from before scoping carried no scope at all, and they are read back as global so
 * nothing a user already tuned disappears.
 */
export type ElementOverrideScope = "global" | (string & {});

export type ElementOverride = Readonly<{
  selector: string;
  property: ElementOverrideProperty;
  value: string;
  /**
   * The page this override paints on, or "global" for every page. Left out by saves written
   * before scoping existed; those are read back as global so nothing already tuned disappears.
   */
  scope?: ElementOverrideScope;
}>;

export const GLOBAL_SCOPE = "global" as const;

const STORAGE_KEY = "ortres:theme-element-overrides:v1";
const HEX_COLOR = /^#[0-9a-f]{6}$/i;
/** Transparency for "backdrop-filter" as a percentage, e.g. "40%" (older saves used "12px"). */
const BLUR_LENGTH = /^(?:\d{1,2}px|(?:100|\d{1,2})%)$/;
/** Older saves stored a blur radius against a 24px scale. */
const LEGACY_MAX_BLUR_PX = 24;

/** Converts a stored transparency ("40%" or legacy "12px") to 0–100. */
export function transparencyPercentOf(value: string | undefined): number {
  if (value === undefined) return 0;
  const amount = Number.parseFloat(value);
  if (!Number.isFinite(amount)) return 0;
  const percent = value.endsWith("px") ? (amount / LEGACY_MAX_BLUR_PX) * 100 : amount;
  return Math.max(0, Math.min(100, Math.round(percent)));
}

function isValidOverrideValue(property: ElementOverrideProperty, value: string): boolean {
  if (property === "backdrop-filter") return BLUR_LENGTH.test(value);
  if (property === "border-color" && value === "transparent") return true;
  return HEX_COLOR.test(value);
}

/**
 * A stored scope is either the global marker or an absolute route path. Anything else
 * (an older save with no scope, or a hand-edited one) is treated as global, so the entry
 * still paints exactly where it painted before scoping existed.
 */
function normalizeStoredScope(value: unknown): ElementOverrideScope {
  return typeof value === "string" && value.startsWith("/") ? value : GLOBAL_SCOPE;
}

/** The scope a stored entry paints on, treating a missing one as global. */
function entryScope(entry: ElementOverride): ElementOverrideScope {
  return normalizeStoredScope(entry.scope);
}

let overridesByTheme: Readonly<Record<string, ReadonlyArray<ElementOverride>>> = readOverrides();

function readOverrides(): Record<string, ElementOverride[]> {
  if (typeof window === "undefined") return {};
  try {
    const raw = window.localStorage.getItem(STORAGE_KEY);
    if (!raw) return {};
    const parsed: unknown = JSON.parse(raw);
    if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) return {};
    const next: Record<string, ElementOverride[]> = {};
    for (const [themeId, value] of Object.entries(parsed)) {
      if (!Array.isArray(value)) continue;
      next[themeId] = value.flatMap((entry): ElementOverride[] => {
        if (typeof entry !== "object" || entry === null) return [];
        const { property, selector, value: color, scope } = entry as Record<string, unknown>;
        if (typeof selector !== "string" || selector.length === 0) return [];
        if (
          property !== "color" &&
          property !== "background-color" &&
          property !== "border-color" &&
          property !== "backdrop-filter"
        )
          return [];
        if (typeof color !== "string" || !isValidOverrideValue(property, color)) return [];
        return [{ selector, property, value: color, scope: normalizeStoredScope(scope) }];
      });
    }
    return next;
  } catch {
    return {};
  }
}

function persist(): void {
  if (typeof window === "undefined") return;
  try {
    window.localStorage.setItem(STORAGE_KEY, JSON.stringify(overridesByTheme));
  } catch {}
}

function withTheme(
  themeId: string,
  update: (current: ReadonlyArray<ElementOverride>) => ReadonlyArray<ElementOverride>,
): void {
  const next = { ...overridesByTheme, [themeId]: update(overridesByTheme[themeId] ?? []) };
  overridesByTheme = next;
  persist();
}

/**
 * Overrides for a scheme. Without a scope this is every entry; with one it is the entries that
 * paint on that page, which is global entries plus the ones scoped to it, since the editor shows
 * what the user is actually seeing on the current page.
 */
export function getElementOverrides(
  themeId: string,
  scope?: ElementOverrideScope,
): ReadonlyArray<ElementOverride> {
  const all = overridesByTheme[themeId] ?? [];
  if (scope === undefined) return all;
  const target = normalizeStoredScope(scope);
  return all.filter((entry) => entryScope(entry) === GLOBAL_SCOPE || entryScope(entry) === target);
}

export function setElementOverride(
  themeId: string,
  selector: string,
  property: ElementOverrideProperty,
  value: string,
  scope: ElementOverrideScope = GLOBAL_SCOPE,
): void {
  if (!isValidOverrideValue(property, value)) return;
  const target = normalizeStoredScope(scope);
  withTheme(themeId, (current) => [
    ...current.filter(
      (entry) =>
        entry.selector !== selector || entry.property !== property || entryScope(entry) !== target,
    ),
    { selector, property, value, scope: target },
  ]);
}

export function removeElementOverride(
  themeId: string,
  selector: string,
  property: ElementOverrideProperty,
  scope: ElementOverrideScope = GLOBAL_SCOPE,
): void {
  const target = normalizeStoredScope(scope);
  withTheme(themeId, (current) =>
    current.filter(
      (entry) =>
        entry.selector !== selector || entry.property !== property || entryScope(entry) !== target,
    ),
  );
}

export function resetElementOverrides(
  themeId: string,
  selector: string,
  scope: ElementOverrideScope = GLOBAL_SCOPE,
): void {
  const target = normalizeStoredScope(scope);
  withTheme(themeId, (current) =>
    current.filter((entry) => entry.selector !== selector || entryScope(entry) !== target),
  );
}

export function replaceElementOverrides(
  themeId: string,
  overrides: ReadonlyArray<ElementOverride>,
): void {
  // Cancel restores a snapshot taken before editing. Normalize here too: a legacy entry with no
  // scope has to go back as global rather than as a route literally named "undefined".
  withTheme(themeId, () => overrides.map((entry) => ({ ...entry, scope: entryScope(entry) })));
}

/** A scoped override only paints while its page is the one showing; global has no prefix. */
function scopedSelector(scope: ElementOverrideScope, selector: string): string {
  return `${scope === GLOBAL_SCOPE ? "" : `html[data-route="${escapeAttributeValue(scope)}"] `}${selector}`;
}

export function elementOverridesCss(themeId: string): string | null {
  const stored = overridesByTheme[themeId];
  if (!stored || stored.length === 0) return null;
  // Legacy saves carry no scope; read them back as global so every rule below is explicit.
  const overrides = stored.map((entry) => ({ ...entry, scope: entryScope(entry) }));
  // Both maps are keyed by scope as well as selector: the same positional path can appear on two
  // pages with different values, and the transparent fill must be resolved per page.
  const transparencyByKey = new Map(
    overrides
      .filter((entry) => entry.property === "backdrop-filter")
      .map((entry) => [
        `${entry.scope}\u0000${entry.selector}`,
        transparencyPercentOf(entry.value),
      ]),
  );
  const pseudoFilled = new Set(
    overrides
      .filter(
        (entry) => entry.property === "background-color" && entry.selector.endsWith("::before"),
      )
      .map((entry) => `${entry.scope}\u0000${entry.selector.replace(/::before$/, "")}`),
  );
  const rules = overrides.map(({ property, selector, value, scope }) => {
    const target = scopedSelector(scope, selector);
    if (property === "backdrop-filter") {
      if (transparencyPercentOf(value) === 0) return "";
      // A see-through panel shows what is behind it as is: drop its own frosting (the composer
      // glass blur) and the grain texture, which would otherwise leave it looking cloudy.
      return `${target}, ${scopedSelector(scope, `${selector}::before`)} { backdrop-filter: none !important; -webkit-backdrop-filter: none !important; --glass-blur: 0px !important; background-image: none !important; }`;
    }
    if (property === "background-color") {
      const base = selector.replace(/::before$/, "");
      const transparency = transparencyByKey.get(`${scope}\u0000${base}`) ?? 0;
      let fill = value;
      if (transparency > 0) {
        // 100% leaves no fill at all. When the panel paints through ::before, only that layer
        // keeps the fill; stacking two see-through fills would make the panel denser.
        const opacity =
          selector === base && pseudoFilled.has(`${scope}\u0000${base}`)
            ? 0
            : Math.max(0, 100 - transparency);
        fill = `color-mix(in srgb, ${value} ${opacity}%, transparent)`;
      }
      // Some panels paint through a token instead of their own background (the composer glass).
      return `${target} { background-color: ${fill} !important; --chat-composer-glass-surface: ${fill} !important; }`;
    }
    if (property === "border-color") {
      // The composer draws its outline from --chat-composer-outline on an ::after ring. Turning
      // the border off removes its width too; a transparent 1px edge would show the page behind it.
      const borderOff = value === "transparent";
      return `${target} { border-color: ${value} !important;${borderOff ? " border-style: none !important;" : ""} --chat-composer-outline: ${value} !important; }`;
    }
    return `${target} { ${property}: ${value} !important; }`;
  });
  // The sidebar stage artwork sits above the header's own background; dim it so a chosen
  // header background colour is visible. The header is shared chrome, so only a global edit to
  // it dims the artwork on every page.
  if (
    overrides.some(
      (entry) =>
        entry.property === "background-color" &&
        entry.scope === GLOBAL_SCOPE &&
        entry.selector.includes("[data-sidebar-chrome-header]"),
    )
  ) {
    rules.push("[data-sidebar-chrome-header] .sidebar-stage-backdrop { opacity: 0 !important; }");
  }
  return rules.join("\n");
}

function escapeAttributeValue(value: string): string {
  return value.replace(/["\\]/g, "\\$&");
}

function elementSegment(element: Element): string {
  const tag = element.tagName.toLowerCase();
  const parent = element.parentElement;
  if (!parent) return tag;
  const index = Array.prototype.indexOf.call(parent.children, element) + 1;
  return `${tag}:nth-child(${index})`;
}

/** A selector that survives React re-renders until the layout around it changes. */
export function buildElementSelector(element: Element): string {
  const parts: string[] = [];
  let node: Element | null = element;
  let anchored = false;
  while (node !== null && node !== document.body && node !== document.documentElement) {
    const testId = node.getAttribute("data-testid");
    const id = node.id;
    const slot = node.getAttribute("data-slot");
    if (node.hasAttribute("data-sidebar-chrome-header")) {
      parts.unshift("[data-sidebar-chrome-header]");
      anchored = true;
      break;
    }
    if (node.hasAttribute("data-app-rail")) {
      parts.unshift("[data-app-rail]");
      anchored = true;
      break;
    }
    if (testId) {
      parts.unshift(`[data-testid="${escapeAttributeValue(testId)}"]`);
      anchored = true;
      break;
    }
    if (id) {
      parts.unshift(`#${window.CSS.escape(id)}`);
      anchored = true;
      break;
    }
    if (slot) {
      // Only a slot unique across the whole document is a safe anchor. One that repeats belongs to
      // a repeated control (a list row), so it is skipped and the walk continues upward to a
      // stable ancestor rather than pinning a path that matches the wrong copy elsewhere.
      if (document.querySelectorAll(`[data-slot="${escapeAttributeValue(slot)}"]`).length === 1) {
        parts.unshift(`[data-slot="${escapeAttributeValue(slot)}"]`);
        anchored = true;
        break;
      }
    }
    parts.unshift(elementSegment(node));
    node = node.parentElement;
  }
  const path = parts.join(" > ");
  // An unanchored path would have to start from <body> with nth-child steps, which is the most
  // fragile kind of selector: any page whose children shift breaks it. Prefer the document root,
  // which is a single stable element no re-render can move. The route scope keeps the rule on its
  // own page, so it never bleeds onto another route the way a bare body path would.
  return anchored ? path : `html > ${path}`;
}

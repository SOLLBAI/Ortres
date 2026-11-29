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

export type ElementOverride = Readonly<{
  selector: string;
  property: ElementOverrideProperty;
  value: string;
}>;

const STORAGE_KEY = "t3code:theme-element-overrides:v1";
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
        const { property, selector, value: color } = entry as Record<string, unknown>;
        if (typeof selector !== "string" || selector.length === 0) return [];
        if (
          property !== "color" &&
          property !== "background-color" &&
          property !== "border-color" &&
          property !== "backdrop-filter"
        )
          return [];
        if (typeof color !== "string" || !isValidOverrideValue(property, color)) return [];
        return [{ selector, property, value: color }];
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

export function getElementOverrides(themeId: string): ReadonlyArray<ElementOverride> {
  return overridesByTheme[themeId] ?? [];
}

export function setElementOverride(
  themeId: string,
  selector: string,
  property: ElementOverrideProperty,
  value: string,
): void {
  if (!isValidOverrideValue(property, value)) return;
  withTheme(themeId, (current) => [
    ...current.filter((entry) => entry.selector !== selector || entry.property !== property),
    { selector, property, value },
  ]);
}

export function removeElementOverride(
  themeId: string,
  selector: string,
  property: ElementOverrideProperty,
): void {
  withTheme(themeId, (current) =>
    current.filter((entry) => entry.selector !== selector || entry.property !== property),
  );
}

export function resetElementOverrides(themeId: string, selector: string): void {
  withTheme(themeId, (current) => current.filter((entry) => entry.selector !== selector));
}

export function replaceElementOverrides(
  themeId: string,
  overrides: ReadonlyArray<ElementOverride>,
): void {
  withTheme(themeId, () => [...overrides]);
}

export function elementOverridesCss(themeId: string): string | null {
  const overrides = overridesByTheme[themeId];
  if (!overrides || overrides.length === 0) return null;
  const transparencyBySelector = new Map(
    overrides
      .filter((entry) => entry.property === "backdrop-filter")
      .map((entry) => [entry.selector, transparencyPercentOf(entry.value)] as const),
  );
  const pseudoFilled = new Set(
    overrides
      .filter(
        (entry) => entry.property === "background-color" && entry.selector.endsWith("::before"),
      )
      .map((entry) => entry.selector.replace(/::before$/, "")),
  );
  const rules = overrides.map(({ property, selector, value }) => {
    if (property === "backdrop-filter") {
      if (transparencyPercentOf(value) === 0) return "";
      // A see-through panel shows what is behind it as is: drop its own frosting (the composer
      // glass blur) and the grain texture, which would otherwise leave it looking cloudy.
      return `${selector}, ${selector}::before { backdrop-filter: none !important; -webkit-backdrop-filter: none !important; --glass-blur: 0px !important; background-image: none !important; }`;
    }
    if (property === "background-color") {
      const base = selector.replace(/::before$/, "");
      const transparency = transparencyBySelector.get(base) ?? 0;
      let fill = value;
      if (transparency > 0) {
        // 100% leaves no fill at all. When the panel paints through ::before, only that layer
        // keeps the fill; stacking two see-through fills would make the panel denser.
        const opacity =
          selector === base && pseudoFilled.has(base) ? 0 : Math.max(0, 100 - transparency);
        fill = `color-mix(in srgb, ${value} ${opacity}%, transparent)`;
      }
      // Some panels paint through a token instead of their own background (the composer glass).
      return `${selector} { background-color: ${fill} !important; --chat-composer-glass-surface: ${fill} !important; }`;
    }
    if (property === "border-color") {
      // The composer draws its outline from --chat-composer-outline on an ::after ring. Turning
      // the border off removes its width too; a transparent 1px edge would show the page behind it.
      const borderOff = value === "transparent";
      return `${selector} { border-color: ${value} !important;${borderOff ? " border-style: none !important;" : ""} --chat-composer-outline: ${value} !important; }`;
    }
    return `${selector} { ${property}: ${value} !important; }`;
  });
  // The sidebar stage artwork sits above the header's own background; dim it so a chosen
  // header background colour is visible.
  if (
    overrides.some(
      (entry) =>
        entry.property === "background-color" &&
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
    if (
      slot &&
      document.querySelectorAll(`[data-slot="${escapeAttributeValue(slot)}"]`).length === 1
    ) {
      parts.unshift(`[data-slot="${escapeAttributeValue(slot)}"]`);
      anchored = true;
      break;
    }
    parts.unshift(elementSegment(node));
    node = node.parentElement;
  }
  const path = parts.join(" > ");
  return anchored ? path : `body > ${path}`;
}

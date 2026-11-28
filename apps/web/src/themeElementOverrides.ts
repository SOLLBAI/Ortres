/**
 * Per-element color overrides for the in-place custom scheme editor. A right-click edit applies to
 * the one element it targets, so a text or a panel can differ from the rest of its theme role.
 * Rules are stored per scheme and appended to the theme CSS, so they survive reloads.
 */

export type ElementOverrideProperty = "color" | "background-color";

export type ElementOverride = Readonly<{
  selector: string;
  property: ElementOverrideProperty;
  value: string;
}>;

const STORAGE_KEY = "t3code:theme-element-overrides:v1";
const HEX_COLOR = /^#[0-9a-f]{6}$/i;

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
        if (property !== "color" && property !== "background-color") return [];
        if (typeof color !== "string" || !HEX_COLOR.test(color)) return [];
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
  if (!HEX_COLOR.test(value)) return;
  withTheme(themeId, (current) => [
    ...current.filter((entry) => entry.selector !== selector || entry.property !== property),
    { selector, property, value },
  ]);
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
  const rules = overrides.map(
    ({ property, selector, value }) => `${selector} { ${property}: ${value} !important; }`,
  );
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

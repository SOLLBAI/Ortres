/**
 * Theme-level background effects, kept beside the palette. Colors live in the theme definition so
 * they can be exported; a gradient and a blur are device preferences for how the palette is shown.
 */

export type ThemeGradient = Readonly<{
  from: string;
  to: string;
  angle: number;
}>;

export type ThemeEffects = Readonly<{
  gradient?: ThemeGradient;
  blur?: number;
}>;

const STORAGE_KEY = "t3code:theme-effects:v1";
const MAX_BLUR = 24;
const HEX_COLOR = /^#[0-9a-f]{6}$/i;

let effects: Readonly<Record<string, ThemeEffects>> = readEffects();

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function parseGradient(value: unknown): ThemeGradient | undefined {
  if (!isRecord(value)) return undefined;
  const { angle, from, to } = value;
  if (typeof from !== "string" || !HEX_COLOR.test(from)) return undefined;
  if (typeof to !== "string" || !HEX_COLOR.test(to)) return undefined;
  if (typeof angle !== "number" || !Number.isFinite(angle)) return undefined;
  return { from, to, angle: Math.min(360, Math.max(0, Math.round(angle))) };
}

function parseThemeEffects(value: unknown): ThemeEffects {
  if (!isRecord(value)) return {};
  const gradient = parseGradient(value.gradient);
  const blur =
    typeof value.blur === "number" && Number.isFinite(value.blur)
      ? Math.min(MAX_BLUR, Math.max(0, Math.round(value.blur)))
      : undefined;
  return { ...(gradient ? { gradient } : {}), ...(blur ? { blur } : {}) };
}

function readEffects(): Record<string, ThemeEffects> {
  if (typeof window === "undefined") return {};
  try {
    const raw = window.localStorage.getItem(STORAGE_KEY);
    if (!raw) return {};
    const parsed: unknown = JSON.parse(raw);
    if (!isRecord(parsed)) return {};
    const next: Record<string, ThemeEffects> = {};
    for (const [themeId, value] of Object.entries(parsed)) {
      const parsedEffects = parseThemeEffects(value);
      if (parsedEffects.gradient || parsedEffects.blur) next[themeId] = parsedEffects;
    }
    return next;
  } catch {
    return {};
  }
}

function persist(): void {
  if (typeof window === "undefined") return;
  try {
    window.localStorage.setItem(STORAGE_KEY, JSON.stringify(effects));
  } catch {}
}

export function getThemeEffects(themeId: string | null | undefined): ThemeEffects | null {
  if (!themeId) return null;
  const stored = effects[themeId];
  return stored?.gradient || stored?.blur ? stored : null;
}

export function setThemeEffects(themeId: string, next: ThemeEffects): void {
  const parsed = parseThemeEffects(next);
  const snapshot = { ...effects };
  if (parsed.gradient || parsed.blur) snapshot[themeId] = parsed;
  else delete snapshot[themeId];
  effects = snapshot;
  persist();
}

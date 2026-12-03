/**
 * The CSS alpha for glass fills, or null when the setting cannot be trusted.
 *
 * Every glass surface feeds `--glass-opacity` into a `color-mix()`. A missing or malformed
 * value makes that declaration invalid, so the element paints with no background at all —
 * the composer went fully transparent. Fall back to the stylesheet default instead.
 */
export function glassOpacityCssValue(value: unknown): string | null {
  if (typeof value !== "number" || !Number.isFinite(value)) return null;
  const rounded = Math.round(value);
  if (rounded < 0 || rounded > 100) return null;
  return `${rounded}%`;
}

/**
 * Bounds for the team chat composer's textarea height in pixels.
 *
 * `min-h-8` is the one-line compact height; `max-h-28` (7rem) is about four
 * wrapped lines at `text-xs` once the textarea padding is included, after
 * which the textarea scrolls internally instead of growing further.
 */
export const COMPOSER_MIN_HEIGHT_PX = 32;
export const COMPOSER_MAX_HEIGHT_PX = 112;

/** Clamps a measured textarea content height to the composer's one-to-four-line range. */
export function clampComposerHeight(
  scrollHeight: number,
  min = COMPOSER_MIN_HEIGHT_PX,
  max = COMPOSER_MAX_HEIGHT_PX,
): number {
  if (!Number.isFinite(scrollHeight)) return min;
  return Math.min(Math.max(scrollHeight, min), max);
}

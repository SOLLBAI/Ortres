import { getThemeDefinition } from "../themePalette";
import { useRenderedAppearance, useTheme } from "./useTheme";

/** The saved color scheme currently painted for the rendered appearance. */
export function useActiveSchemeId(): string | null {
  const { theme, themeHalves } = useTheme();
  const appearance = useRenderedAppearance();
  return themeHalves?.[appearance] ?? getThemeDefinition(theme)?.id ?? null;
}

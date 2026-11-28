import { useEffect } from "react";

import { useActiveSchemeId } from "../hooks/useActiveScheme";
import { removeHtmlBackground } from "../htmlBackgroundStore";
import { useRenderedAppearance, useTheme } from "../hooks/useTheme";
import { mirrorCustomSchemeFrom, MIRRORED_CUSTOM_THEME_ID } from "../themePalette";

/** Keeps the Custom scheme in step with the standard scheme the user last selected. */
export function CustomSchemeMirror() {
  const { themeHalves } = useTheme();
  const activeSchemeId = useActiveSchemeId();
  const appearance = useRenderedAppearance();
  const mirrorInUse =
    themeHalves?.light === MIRRORED_CUSTOM_THEME_ID ||
    themeHalves?.dark === MIRRORED_CUSTOM_THEME_ID;

  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- mirrors the selected scheme into Custom
  useEffect(() => {
    if (mirrorInUse) return;
    mirrorCustomSchemeFrom(activeSchemeId, appearance);
    removeHtmlBackground(MIRRORED_CUSTOM_THEME_ID);
  }, [activeSchemeId, appearance, mirrorInUse]);

  return null;
}

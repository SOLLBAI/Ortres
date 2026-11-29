import { create } from "zustand";

import { getThemeDefinition, updateCustomTheme, type ThemeDefinition } from "./themePalette";
import {
  getElementOverrides,
  replaceElementOverrides,
  type ElementOverride,
} from "./themeElementOverrides";
import { getThemeEffects, setThemeEffects, type ThemeEffects } from "./themeEffectsStore";
import {
  getHtmlBackground,
  restoreHtmlBackground,
  type HtmlBackgroundSetting,
} from "./htmlBackgroundStore";
import { readThemeSelection, refreshTheme, restoreThemeSelection } from "./hooks/useTheme";

type ThemeSelection = ReturnType<typeof readThemeSelection>;

export type CustomSchemeEditSession = Readonly<{
  themeId: string;
  label: string;
  /** Everything needed to undo the whole session when the user cancels. */
  snapshotTheme: ThemeDefinition | null;
  snapshotEffects: ThemeEffects | null;
  snapshotOverrides: ReadonlyArray<ElementOverride>;
  snapshotHtmlBackground: HtmlBackgroundSetting | null;
  /** The scheme selected before editing started; Cancel switches back to it. */
  previousSelection: ThemeSelection | null;
}>;

type CustomSchemeEditStore = {
  session: CustomSchemeEditSession | null;
  begin: (input: {
    themeId: string;
    label: string;
    previousSelection?: ThemeSelection | null;
  }) => void;
  end: () => void;
  cancel: () => void;
};

export const useCustomSchemeEditStore = create<CustomSchemeEditStore>((set, get) => ({
  session: null,
  begin: ({ label, themeId, previousSelection = null }) =>
    set({
      session: {
        themeId,
        label,
        snapshotTheme: getThemeDefinition(themeId) ?? null,
        snapshotEffects: getThemeEffects(themeId),
        snapshotOverrides: [...getElementOverrides(themeId)],
        snapshotHtmlBackground: getHtmlBackground(themeId),
        previousSelection,
      },
    }),
  end: () => set({ session: null }),
  cancel: () => {
    const session = get().session;
    if (session === null) return;
    // Leave the session first so the editor does not treat the scheme switch below as "Done".
    set({ session: null });
    if (session.snapshotTheme !== null) {
      try {
        updateCustomTheme(session.snapshotTheme);
      } catch {}
    }
    setThemeEffects(session.themeId, session.snapshotEffects ?? {});
    replaceElementOverrides(session.themeId, session.snapshotOverrides);
    restoreHtmlBackground(session.themeId, session.snapshotHtmlBackground);
    if (session.previousSelection !== null) {
      restoreThemeSelection(session.previousSelection.theme, session.previousSelection.halvesRaw);
    }
    refreshTheme();
  },
}));

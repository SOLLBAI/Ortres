import { create } from "zustand";

import { getThemeDefinition, updateCustomTheme, type ThemeDefinition } from "./themePalette";
import {
  getElementOverrides,
  replaceElementOverrides,
  type ElementOverride,
} from "./themeElementOverrides";
import { getThemeEffects, setThemeEffects, type ThemeEffects } from "./themeEffectsStore";

export type CustomSchemeEditSession = Readonly<{
  themeId: string;
  label: string;
  /** Everything needed to undo the whole session when the user cancels. */
  snapshotTheme: ThemeDefinition | null;
  snapshotEffects: ThemeEffects | null;
  snapshotOverrides: ReadonlyArray<ElementOverride>;
}>;

type CustomSchemeEditStore = {
  session: CustomSchemeEditSession | null;
  begin: (input: { themeId: string; label: string }) => void;
  end: () => void;
  cancel: () => void;
};

export const useCustomSchemeEditStore = create<CustomSchemeEditStore>((set, get) => ({
  session: null,
  begin: ({ label, themeId }) =>
    set({
      session: {
        themeId,
        label,
        snapshotTheme: getThemeDefinition(themeId) ?? null,
        snapshotEffects: getThemeEffects(themeId),
        snapshotOverrides: getElementOverrides(themeId),
      },
    }),
  end: () => set({ session: null }),
  cancel: () => {
    const session = get().session;
    if (session === null) return;
    if (session.snapshotTheme !== null) {
      try {
        updateCustomTheme(session.snapshotTheme);
      } catch {}
    }
    setThemeEffects(session.themeId, session.snapshotEffects ?? {});
    replaceElementOverrides(session.themeId, session.snapshotOverrides);
    set({ session: null });
  },
}));

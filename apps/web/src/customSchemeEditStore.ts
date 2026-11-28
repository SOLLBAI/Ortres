import { create } from "zustand";

export type CustomSchemeEditSession = Readonly<{
  themeId: string;
  label: string;
}>;

type CustomSchemeEditStore = {
  session: CustomSchemeEditSession | null;
  begin: (session: CustomSchemeEditSession) => void;
  end: () => void;
};

export const useCustomSchemeEditStore = create<CustomSchemeEditStore>((set) => ({
  session: null,
  begin: (session) => set({ session }),
  end: () => set({ session: null }),
}));

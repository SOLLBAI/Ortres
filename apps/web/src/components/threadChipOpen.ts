import { createContext } from "react";

/**
 * Lets a page open a thread chip's thread in place. Returns true when it did; the chip then
 * skips its own route change.
 */
export const ThreadChipOpenContext = createContext<
  ((ref: { readonly environmentId: string; readonly threadId: string }) => boolean) | null
>(null);

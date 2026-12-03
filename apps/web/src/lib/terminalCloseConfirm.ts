import { msg } from "gt-react";

import { ensureClientSettingsHydrated, getClientSettings } from "~/hooks/useSettings";
import { m } from "~/i18n/messages";
import { readLocalApi } from "~/localApi";

let pendingConfirmations = 0;

/** Whether a terminal-close action is waiting on settings or user confirmation. */
export function isTerminalCloseConfirmPending(): boolean {
  return pendingConfirmations > 0;
}

/** Runs `close` once the user agrees to close every terminal in `labels`; no terminals needs no consent. */
export async function closeTerminalsAfterConfirm(
  labels: readonly string[],
  close: () => void,
): Promise<boolean> {
  const [first, ...rest] = labels;
  if (first !== undefined && !(await confirmTerminalClose([first, ...rest]))) return false;
  close();
  return true;
}

export async function confirmTerminalClose(
  labels: readonly [string, ...string[]],
): Promise<boolean> {
  const localApi = readLocalApi();
  if (!localApi) return true;
  pendingConfirmations += 1;
  try {
    let shouldConfirm = true;
    try {
      await ensureClientSettingsHydrated();
      shouldConfirm = getClientSettings().confirmTerminalClose;
    } catch {
      // If saved settings cannot be read, keep the destructive confirmation.
    }
    if (!shouldConfirm) return true;
    return await localApi.dialogs.confirm(
      labels.length === 1
        ? [
            m(msg('Close terminal "{label}"?', { label: labels[0] })),
            m(msg("This stops the running process and clears its history.")),
          ].join("\n")
        : [
            m(
              msg("Close {count, plural, one {{count} terminal} other {{count} terminals}}?", {
                count: labels.length,
              }),
            ),
            m(
              msg("This stops their running processes and clears their histories: {labels}.", {
                labels: labels.map((label) => `"${label}"`).join(", "),
              }),
            ),
          ].join("\n"),
      { variant: "destructive" },
    );
  } catch {
    return false;
  } finally {
    pendingConfirmations -= 1;
  }
}

/**
 * Composer drafts kept outside the component, per conversation. TeamChat unmounts when the
 * reader switches tabs or opens a session; an unsent draft must still be there on return.
 */
const drafts = new Map<string, string>();

export function composerDraft(key: string): string {
  return drafts.get(key) ?? "";
}

export function rememberComposerDraft(key: string, value: string): void {
  if (value.length === 0) drafts.delete(key);
  else drafts.set(key, value);
}

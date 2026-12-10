/** Names are compared trimmed and case-insensitively across the whole workspace. */
export function normalizedName(name: string): string {
  return name.trim().toLocaleLowerCase();
}

/**
 * A free name for an item restored from the undo window: "{name} (restored)", then
 * "{name} (restored 2)", and so on. The caller decides what "taken" means.
 */
export function nextRestoredName(
  baseName: string,
  isTaken: (candidate: string) => boolean,
): string {
  const base = baseName.trim();
  const first = `${base} (restored)`;
  if (!isTaken(first)) return first;
  for (let index = 2; ; index += 1) {
    const candidate = `${base} (restored ${index})`;
    if (!isTaken(candidate)) return candidate;
  }
}

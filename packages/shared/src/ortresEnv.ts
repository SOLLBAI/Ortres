// @effect-diagnostics globalConsole:off - Startup aliases env names before any Effect logger exists.
/**
 * Environment variables keep their old `T3CODE_*` names in most of the codebase. At startup we copy
 * every `ORTRES_*` value onto its legacy name (the new name wins) and warn once when only the old
 * name is set, so the rest of the app reads one set of names while users can migrate at their pace.
 */
const ORTRES_ENV_PREFIX = "ORTRES_";
const T3CODE_ENV_PREFIX = "T3CODE_";

const isT3CodeEnvName = (name: string): boolean => name.startsWith(T3CODE_ENV_PREFIX);

const isOrtresEnvName = (name: string): boolean => name.startsWith(ORTRES_ENV_PREFIX);

/** `T3CODE_PORT` -> `ORTRES_PORT`. */
export const ortresEnvName = (name: string): string =>
  `${ORTRES_ENV_PREFIX}${name.slice(T3CODE_ENV_PREFIX.length)}`;

/** `ORTRES_PORT` -> `T3CODE_PORT`. */
export const legacyEnvName = (name: string): string =>
  `${T3CODE_ENV_PREFIX}${name.slice(ORTRES_ENV_PREFIX.length)}`;

interface OrtresEnvAliasResult {
  /** Legacy names whose new name was already set; the new value won. */
  readonly overridden: ReadonlyArray<string>;
  /** Legacy names used with no new name; they were copied onto the new name. */
  readonly legacyOnly: ReadonlyArray<string>;
}

let warnedAboutLegacyNames = false;

/** Test hook: forget that the one-time deprecation warning was emitted. */
export function resetOrtresEnvWarning(): void {
  warnedAboutLegacyNames = false;
}

/**
 * Makes `ORTRES_*` the names the app reads. Existing `T3CODE_*` readers keep working because each
 * new variable is also written to its legacy name, and legacy-only values are copied forward.
 */
export function applyOrtresEnvAliases(
  env: Record<string, string | undefined>,
  warn: (message: string) => void = (message) => console.warn(message),
): OrtresEnvAliasResult {
  const overridden: string[] = [];
  const legacyOnly: string[] = [];

  for (const name of Object.keys(env)) {
    if (!isOrtresEnvName(name)) continue;
    const value = env[name];
    if (value === undefined) continue;
    const legacy = legacyEnvName(name);
    if (env[legacy] !== undefined && env[legacy] !== value) overridden.push(legacy);
    env[legacy] = value;
  }

  for (const name of Object.keys(env)) {
    if (!isT3CodeEnvName(name)) continue;
    if (env[name] === undefined) continue;
    const alias = ortresEnvName(name);
    if (env[alias] !== undefined) continue;
    env[alias] = env[name];
    legacyOnly.push(name);
  }

  if (legacyOnly.length > 0 && !warnedAboutLegacyNames) {
    warnedAboutLegacyNames = true;
    warn(
      `T3CODE_* environment variables are deprecated and will be removed in a future release. Rename them to ORTRES_* (for example ${legacyOnly
        .slice(0, 3)
        .map((name) => `${name} -> ${ortresEnvName(name)}`)
        .join(", ")}). The old names keep working for now.`,
    );
  }

  return { overridden, legacyOnly };
}

/** The home the user chose, whichever name they used; the new name wins. */
export function readConfiguredHome(env: Record<string, string | undefined>): string | undefined {
  const value = env.ORTRES_HOME ?? env.T3CODE_HOME;
  const trimmed = value?.trim();
  return trimmed !== undefined && trimmed.length > 0 ? trimmed : undefined;
}

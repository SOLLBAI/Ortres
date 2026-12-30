import * as Option from "effect/Option";

export type JoinPath = (first: string, ...segments: string[]) => string;

function normalizeConfiguredBaseDir(t3Home: Option.Option<string>): Option.Option<string> {
  if (Option.isNone(t3Home)) {
    return Option.none();
  }
  const trimmed = t3Home.value.trim();
  return trimmed.length > 0 ? Option.some(trimmed) : Option.none();
}

export function resolveDesktopBaseDir(input: {
  readonly homeDirectory: string;
  readonly joinPath: JoinPath;
  readonly t3Home: Option.Option<string>;
  /** Used when no home is configured: the legacy folder, after a move that had to be left alone. */
  readonly legacyHome?: Option.Option<string>;
  readonly isDevelopment: boolean;
}): string {
  return Option.getOrElse(normalizeConfiguredBaseDir(input.t3Home), () => {
    const home = Option.getOrElse(
      normalizeConfiguredBaseDir(input.legacyHome ?? Option.none()),
      () => input.joinPath(input.homeDirectory, ".ortres"),
    );
    // ortresd always keeps its state in `<home>/userdata`, which here is the installed app's.
    return input.isDevelopment ? input.joinPath(home, "dev") : home;
  });
}

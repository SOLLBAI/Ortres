/** Stable builds show no stage badge; pre-release (preview) builds show "Beta". */
export type MobileStageLabel = "Beta" | "Dev" | null;

export function resolveMobileStageLabel(appVariant: unknown): MobileStageLabel {
  if (appVariant === "development") return "Dev";
  if (appVariant === "preview") return "Beta";
  return null;
}

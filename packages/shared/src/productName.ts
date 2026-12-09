/** The product's display name. Technical identifiers (t3 CLI, ~/.t3, t3code://) keep their own names. */
export const PRODUCT_NAME = "Ortres";

/**
 * The name shown for a build stage: stable builds show the bare name, pre-release builds
 * (nightly, preview) show "(Beta)", and development builds "(Dev)".
 */
export function formatProductDisplayName(
  stageLabel: string,
  baseName: string = PRODUCT_NAME,
): string {
  const stage = stageLabel.trim().toLowerCase();
  if (stage === "" || stage === "stable" || stage === "latest") return baseName;
  if (stage === "nightly" || stage === "preview" || stage === "beta") return `${baseName} (Beta)`;
  return `${baseName} (${stageLabel.trim()})`;
}

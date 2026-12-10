import type { PullRequestChangeBreakdown } from "@ortres/contracts";
import { summarizeChangedFiles } from "@ortres/shared/changedFileKind";
import type { ProviderFileStats } from "@ortres/source-control-core/server/PullRequestProvider";

export function toChangeBreakdown(stats: ProviderFileStats): PullRequestChangeBreakdown {
  if (stats.truncated) return null;
  return summarizeChangedFiles(stats.files);
}

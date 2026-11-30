import type {
  MarketplaceCategory,
  MarketplaceInstallation,
  MarketplaceItem,
} from "@t3tools/contracts";

import { msg } from "gt-react";
import { MARKETPLACE_CATEGORY_LABELS } from "./marketplace.logic";

export function marketplaceCategoryLabel(category: MarketplaceCategory): string {
  return MARKETPLACE_CATEGORY_LABELS[category];
}

export function statusLabel(installation: MarketplaceInstallation): string {
  if (!installation.enabled) return msg("Disabled");
  switch (installation.health) {
    case "connected":
      return msg("Connected");
    case "needs-setup":
      return msg("Needs setup");
    case "error":
      return msg("Error");
    case "disabled":
      return msg("Disabled");
    case "ready":
      return msg("Installed");
    case "unknown":
      return msg("Installed");
  }
}

export function statusVariant(
  installation: MarketplaceInstallation,
): "success" | "warning" | "destructive" | "info" | "secondary" {
  if (!installation.enabled) return "secondary";
  switch (installation.health) {
    case "connected":
      return "success";
    case "needs-setup":
      return "warning";
    case "error":
      return "destructive";
    case "ready":
      return "info";
    case "disabled":
    case "unknown":
      return "secondary";
  }
}

export function installLabel(item: MarketplaceItem): string {
  switch (item.category) {
    case "integration":
      return msg("Connect");
    case "mcp":
      return msg("Install");
    case "skill":
      return msg("Install skill");
    case "agent-template":
      return msg("Use template");
  }
}

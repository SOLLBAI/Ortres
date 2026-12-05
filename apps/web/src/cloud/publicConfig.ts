import {
  clerkFrontendApiHostnameFromPublishableKey,
  relayClerkTokenOptions,
} from "@t3tools/shared/relayAuth";
import { normalizeSecureRelayUrl } from "@t3tools/shared/relayUrl";
import * as Schema from "effect/Schema";

export class CloudPublicConfigMissingError extends Schema.TaggedError<CloudPublicConfigMissingError>()(
  "CloudPublicConfigMissingError",
  {
    key: Schema.Literal("T3CODE_CLERK_JWT_TEMPLATE"),
  },
) {
  override get message(): string {
    return `${this.key} is not configured.`;
  }
}

export interface CloudPublicConfig {
  readonly clerkPublishableKey: string | null;
  readonly clerkJwtTemplate: string | null;
  readonly relayUrl: string | null;
}

export function trimNonEmpty(value: string | undefined): string | null {
  return value?.trim() || null;
}

export function resolveCloudPublicConfig(): CloudPublicConfig {
  return {
    clerkPublishableKey: trimNonEmpty(
      import.meta.env.VITE_CLERK_PUBLISHABLE_KEY as string | undefined,
    ),
    clerkJwtTemplate: trimNonEmpty(import.meta.env.VITE_CLERK_JWT_TEMPLATE as string | undefined),
    relayUrl: normalizeSecureRelayUrl(
      (import.meta.env.VITE_T3CODE_RELAY_URL as string | undefined) ?? "",
    ),
  };
}

/**
 * True only on the origins the production Clerk instance serves: the Electron auth shell, or the
 * HTTPS root the publishable key names and its subdomains. A custom provider hostname (a
 * `.clerk.accounts.dev` tenant) is scoped to exactly that host.
 */
function isProductionOrigin(clerkPublishableKey: string): boolean {
  if (typeof window === "undefined") return false;
  if ("desktopBridge" in window) return true;

  const { location } = window;
  if (location.protocol !== "https:" || location.port !== "") return false;

  let frontendApiHostname: string;
  try {
    frontendApiHostname = clerkFrontendApiHostnameFromPublishableKey(clerkPublishableKey);
  } catch {
    return false;
  }

  const hostname = location.hostname;
  if (frontendApiHostname.startsWith("clerk.")) {
    const root = frontendApiHostname.slice("clerk.".length);
    return hostname === root || hostname.endsWith(`.${root}`);
  }
  return hostname === frontendApiHostname;
}

export function hasCloudPublicConfig(): boolean {
  const { clerkPublishableKey, clerkJwtTemplate, relayUrl } = resolveCloudPublicConfig();
  return (
    clerkPublishableKey !== null &&
    clerkJwtTemplate !== null &&
    relayUrl !== null &&
    isProductionOrigin(clerkPublishableKey)
  );
}

export function resolveRelayClerkTokenOptions() {
  const { clerkJwtTemplate } = resolveCloudPublicConfig();
  if (!clerkJwtTemplate) {
    throw new CloudPublicConfigMissingError({ key: "T3CODE_CLERK_JWT_TEMPLATE" });
  }
  return relayClerkTokenOptions(clerkJwtTemplate);
}

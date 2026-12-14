import type {
  SourceControlDiscoveryResult,
  SourceControlProviderAuth,
  SourceControlProviderDiscoveryItem,
} from "@ortres/contracts";
import * as Option from "effect/Option";

const GITHUB_SOURCE_CONTROL_KIND = "github";

export type GitHubAccount = NonNullable<SourceControlProviderAuth["accounts"]>[number];

export interface RailAccountView {
  readonly connected: boolean;
  readonly login: string | null;
  readonly host: string | null;
  readonly avatarUrl: string | null;
  readonly detail: string | null;
  readonly accounts: ReadonlyArray<GitHubAccount>;
}

const optionValue = <A>(value: Option.Option<A> | undefined): A | null =>
  value === undefined ? null : Option.getOrNull(value);

export function githubProvider(
  discovery: SourceControlDiscoveryResult | null,
): SourceControlProviderDiscoveryItem | null {
  return (
    discovery?.sourceControlProviders.find((item) => item.kind === GITHUB_SOURCE_CONTROL_KIND) ??
    null
  );
}

/** Authenticated logins across every host, the active one first. */
export function connectedGitHubAccounts(
  auth: SourceControlProviderAuth | null,
): ReadonlyArray<GitHubAccount> {
  return (auth?.accounts ?? [])
    .filter((entry) => entry.authenticated)
    .toSorted(
      (left, right) =>
        Number(right.active) - Number(left.active) ||
        left.host.localeCompare(right.host) ||
        left.account.localeCompare(right.account),
    );
}

export function railAccountView(item: SourceControlProviderDiscoveryItem | null): RailAccountView {
  const auth = item?.auth ?? null;
  const connected = auth?.status === "authenticated";
  return {
    connected,
    login: connected ? optionValue(auth?.account) : null,
    host: optionValue(auth?.host),
    avatarUrl: auth?.avatarUrl ?? null,
    detail: optionValue(auth?.detail),
    accounts: connectedGitHubAccounts(auth),
  };
}

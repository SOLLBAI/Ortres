import {
  SourceControlProviderKind,
  type SourceControlProviderDiscoveryItem,
} from "@ortres/contracts";
import * as Option from "effect/Option";
import { describe, expect, it } from "vite-plus/test";

import {
  connectedGitHubAccounts,
  githubAppSignIn,
  githubProvider,
  railAccountView,
} from "./appRailAccount.logic";

const githubItem = (
  auth: SourceControlProviderDiscoveryItem["auth"],
): SourceControlProviderDiscoveryItem => ({
  kind: SourceControlProviderKind.make("github"),
  label: "GitHub",
  status: "available",
  version: Option.some("gh version 2.81.0"),
  installHint: "Install gh.",
  detail: Option.none(),
  auth,
});

describe("githubProvider", () => {
  it("picks GitHub out of a discovery result and handles no answer", () => {
    expect(githubProvider(null)).toBeNull();
    const item = githubItem({
      status: "unauthenticated",
      account: Option.none(),
      host: Option.none(),
      detail: Option.none(),
    });
    expect(githubProvider({ versionControlSystems: [], sourceControlProviders: [item] })).toBe(
      item,
    );
  });
});

describe("githubAppSignIn", () => {
  it("exposes GitHub's app sign-in hosts and revoke link", () => {
    const appSignIn = githubAppSignIn();
    expect(appSignIn).not.toBeNull();
    expect(appSignIn?.hosts).toContain("github.com");
    expect(appSignIn?.revokeUrl).toMatch(/^https:\/\/github\.com\//u);
  });
});

describe("connectedGitHubAccounts", () => {
  it("keeps authenticated logins, active first, then by host and name", () => {
    expect(
      connectedGitHubAccounts({
        status: "authenticated",
        account: Option.some("work"),
        host: Option.some("ghe.acme.test"),
        detail: Option.none(),
        accounts: [
          { host: "github.com", account: "personal", active: false, authenticated: true },
          { host: "github.com", account: "broken", active: false, authenticated: false },
          {
            host: "github.com",
            account: "work",
            active: false,
            authenticated: true,
            environmentVariable: "GH_TOKEN",
          },
          { host: "ghe.acme.test", account: "active", active: true, authenticated: true },
        ],
      }).map((entry) => `${entry.host}:${entry.account}`),
    ).toEqual(["ghe.acme.test:active", "github.com:personal", "github.com:work"]);
  });
});

describe("railAccountView", () => {
  it("reports a connected account with its avatar, host and credential source", () => {
    const view = railAccountView(
      githubItem({
        status: "authenticated",
        account: Option.some("octocat"),
        host: Option.some("github.com"),
        detail: Option.some("Using the GitHub CLI login."),
        avatarUrl: "https://avatars.githubusercontent.com/u/1",
      }),
    );
    expect(view).toEqual({
      connected: true,
      login: "octocat",
      host: "github.com",
      avatarUrl: "https://avatars.githubusercontent.com/u/1",
      detail: "Using the GitHub CLI login.",
      accounts: [],
    });
  });

  it("reports no login when the server has none, and keeps the reason", () => {
    const view = railAccountView(
      githubItem({
        status: "unauthenticated",
        account: Option.some("ignored"),
        host: Option.some("github.com"),
        detail: Option.some("GitHub refused the token in GH_TOKEN."),
      }),
    );
    expect(view).toEqual({
      connected: false,
      login: null,
      host: "github.com",
      avatarUrl: null,
      detail: "GitHub refused the token in GH_TOKEN.",
      accounts: [],
    });
  });
});

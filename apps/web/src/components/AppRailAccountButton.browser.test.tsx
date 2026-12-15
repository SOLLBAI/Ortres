import { SourceControlProviderKind, type SourceControlDiscoveryResult } from "@ortres/contracts";
import * as Option from "effect/Option";
import { describe, expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import { render } from "../../test/render";
import { AppRailAccountButton } from "./AppRailAccountButton";

const state = vi.hoisted(() => ({
  discovery: { data: null as SourceControlDiscoveryResult | null, isPending: false },
}));

vi.mock("../state/query", () => ({
  useEnvironmentQuery: () => ({
    data: state.discovery.data,
    dataUpdatedAt: 0,
    error: null,
    failure: null,
    isPending: state.discovery.isPending,
    isSuccess: state.discovery.data !== null,
    refresh: () => {},
  }),
}));
vi.mock("../state/sourceControl", () => ({
  sourceControlEnvironment: { discovery: () => ({}) },
}));
vi.mock("../state/environments", () => ({
  usePrimaryEnvironmentId: () => "environment-1",
  useEnvironments: () => ({ environments: [] }),
}));

const GITHUB_AUTH = {
  status: "authenticated" as const,
  account: Option.some("octocat"),
  host: Option.some("github.com"),
  detail: Option.some("Using the GitHub CLI login."),
  avatarUrl: "https://avatars.githubusercontent.com/u/1",
};

const discoveryWith = (
  auth: SourceControlDiscoveryResult["sourceControlProviders"][number]["auth"],
): SourceControlDiscoveryResult => ({
  versionControlSystems: [],
  sourceControlProviders: [
    {
      kind: SourceControlProviderKind.make("github"),
      label: "GitHub",
      status: "available",
      version: Option.some("gh version 2.81.0"),
      installHint: "Install gh.",
      detail: Option.none(),
      auth,
    },
  ],
});

describe("the app rail's GitHub account button", () => {
  it("says how to connect when GitHub is not signed in", async () => {
    state.discovery.data = discoveryWith({
      status: "unauthenticated",
      account: Option.none(),
      host: Option.some("github.com"),
      detail: Option.none(),
    });
    await using screen = await render(<AppRailAccountButton />);
    await userEvent.click(screen.getByRole("button", { name: "GitHub account" }));

    await expect.element(page.getByText("Not signed in to GitHub")).toBeInTheDocument();
    await expect.element(page.getByText(/gh auth login/)).toBeInTheDocument();
    await expect.element(page.getByRole("button", { name: "Open Settings" })).toBeInTheDocument();
  });

  it("shows the avatar, login, host and where the credential comes from", async () => {
    state.discovery.data = discoveryWith(GITHUB_AUTH);
    await using screen = await render(<AppRailAccountButton />);
    await userEvent.click(screen.getByRole("button", { name: "GitHub account" }));

    await expect.element(page.getByText("Signed in as @octocat")).toBeInTheDocument();
    await expect.element(page.getByText("Host: github.com")).toBeInTheDocument();
    await expect.element(page.getByText("Using the GitHub CLI login.")).toBeInTheDocument();
    // The trigger shows the same avatar; the popover is in a portal outside the screen.
    expect(
      screen.container.querySelector('img[src="https://avatars.githubusercontent.com/u/1"]'),
    ).toBeInstanceOf(HTMLImageElement);
  });

  it("lists every connected account when more than one host is signed in", async () => {
    state.discovery.data = discoveryWith({
      ...GITHUB_AUTH,
      accounts: [
        { host: "github.com", account: "octocat", active: true, authenticated: true },
        { host: "ghe.acme.test", account: "octo-work", active: false, authenticated: true },
      ],
    });
    await using screen = await render(<AppRailAccountButton />);
    await userEvent.click(screen.getByRole("button", { name: "GitHub account" }));

    await expect.element(page.getByText("Connected accounts")).toBeInTheDocument();
    await expect.element(page.getByText("@octo-work")).toBeInTheDocument();
    await expect.element(page.getByText("Active")).toBeInTheDocument();
  });
});

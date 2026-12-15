import { SourceControlProviderKind, type SourceControlDiscoveryResult } from "@ortres/contracts";
import * as Option from "effect/Option";
import { describe, expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import { render } from "../../test/render";
import { AppRailAccountButton } from "./AppRailAccountButton";

type SignInStatus =
  | { readonly status: "idle" }
  | { readonly status: "starting" }
  | { readonly status: "waiting"; readonly prompt: { readonly userCode: string } }
  | { readonly status: "failed"; readonly message: string };

const state = vi.hoisted(() => ({
  discovery: { data: null as SourceControlDiscoveryResult | null, isPending: false },
  signIn: {
    status: { status: "idle" } as unknown,
    start: vi.fn(),
    cancel: vi.fn(),
  },
  signOut: vi.fn(),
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
vi.mock("../state/sourceControl", async () => {
  const { Atom } = await import("effect/reactivity");
  const permission = Atom.make(true);
  return {
    sourceControlEnvironment: {
      discovery: () => ({}),
      signOut: { permissionAtom: () => permission },
    },
  };
});
vi.mock("../state/use-atom-command", () => ({
  useAtomCommand: () => state.signOut,
}));
vi.mock("../state/environments", () => ({
  usePrimaryEnvironmentId: () => "environment-1",
  useEnvironments: () => ({ environments: [] }),
}));
vi.mock("./sourceControlSignIn", async () => {
  const { createElement } = await import("react");
  return {
    useSourceControlSignIn: () => ({
      canSignIn: true,
      state: state.signIn.status as SignInStatus,
      signIn: state.signIn.start,
      cancel: state.signIn.cancel,
    }),
    SourceControlDeviceCode: ({ code }: { readonly code: string }) =>
      createElement("span", { "data-testid": "device-code" }, code),
  };
});

const GITHUB_AUTH = {
  status: "authenticated" as const,
  account: Option.some("octocat"),
  host: Option.some("github.com"),
  detail: Option.some("Using the GitHub CLI login."),
  avatarUrl: "https://avatars.githubusercontent.com/u/1",
};

const discoveryWith = (
  auth: SourceControlDiscoveryResult["sourceControlProviders"][number]["auth"],
  appSignIn = false,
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
      ...(appSignIn ? { appSignIn } : {}),
    },
  ],
});

const resetSignIn = () => {
  state.signIn.status = { status: "idle" };
  state.signIn.start.mockReset();
  state.signIn.cancel.mockReset();
  state.signOut.mockReset();
  state.signOut.mockResolvedValue({ _tag: "Success", value: undefined });
};

describe("the app rail's GitHub account button", () => {
  it("says how to connect when GitHub is not signed in", async () => {
    resetSignIn();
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

  it("offers the app sign-in when the server enables it", async () => {
    resetSignIn();
    state.discovery.data = discoveryWith(
      {
        status: "unauthenticated",
        account: Option.none(),
        host: Option.some("github.com"),
        detail: Option.none(),
      },
      true,
    );
    await using screen = await render(<AppRailAccountButton />);
    await userEvent.click(screen.getByRole("button", { name: "GitHub account" }));

    const signIn = page.getByRole("button", { name: "Sign in with GitHub" });
    await expect.element(signIn).toBeInTheDocument();
    await userEvent.click(signIn);
    expect(state.signIn.start).toHaveBeenCalledTimes(1);
  });

  it("shows the device code while the sign-in waits for approval", async () => {
    resetSignIn();
    state.signIn.status = {
      status: "waiting",
      prompt: { userCode: "ABCD-1234", verificationUri: "https://github.com/login/device" },
    };
    state.discovery.data = discoveryWith(
      {
        status: "unauthenticated",
        account: Option.none(),
        host: Option.some("github.com"),
        detail: Option.none(),
      },
      true,
    );
    await using screen = await render(<AppRailAccountButton />);
    await userEvent.click(screen.getByRole("button", { name: "GitHub account" }));

    await expect.element(page.getByText("ABCD-1234")).toBeInTheDocument();
    await expect.element(page.getByRole("button", { name: "Cancel" })).toBeInTheDocument();
  });

  it("signs out through the source control RPC and keeps the GitHub manage link", async () => {
    resetSignIn();
    state.discovery.data = discoveryWith(GITHUB_AUTH);
    await using screen = await render(<AppRailAccountButton />);
    await userEvent.click(screen.getByRole("button", { name: "GitHub account" }));

    await expect.element(page.getByRole("link", { name: "Manage on GitHub" })).toBeInTheDocument();
    await userEvent.click(page.getByRole("button", { name: "Sign out" }));

    expect(state.signOut).toHaveBeenCalledWith({
      environmentId: "environment-1",
      input: { provider: "github", host: "github.com" },
    });
  });

  it("shows the avatar, login, host and where the credential comes from", async () => {
    resetSignIn();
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
    resetSignIn();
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

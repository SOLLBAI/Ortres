import type { EnvironmentId } from "@ortres/contracts";
import { thrownErrorMessage } from "@ortres/client-runtime/errors";
import {
  isAtomCommandInterrupted,
  squashAtomCommandFailure,
} from "@ortres/client-runtime/state/runtime";
import { useAtomValue } from "@effect/atom-react";
import { useNavigate } from "@tanstack/react-router";
import { CheckIcon, CopyIcon, ExternalLinkIcon, UserRoundIcon } from "lucide-react";
import { msg, T, useGT, Var } from "gt-react";
import { useState } from "react";

import { useCopyToClipboard } from "../hooks/useCopyToClipboard";
import { m } from "../i18n/messages";
import { useEnvironmentQuery } from "../state/query";
import { sourceControlEnvironment } from "../state/sourceControl";
import { useAtomCommand } from "../state/use-atom-command";
import { useEnvironments, usePrimaryEnvironmentId } from "../state/environments";
import {
  GITHUB_SOURCE_CONTROL_KIND,
  githubAppSignIn,
  githubProvider,
  railAccountView,
  type GitHubAccount,
  type RailAccountView,
} from "./appRailAccount.logic";
import { SourceControlDeviceCode, useSourceControlSignIn } from "./sourceControlSignIn";
import { Button, InlineButton } from "./ui/button";
import { Popover, PopoverClose, PopoverPopup, PopoverTitle, PopoverTrigger } from "./ui/popover";
import { Spinner } from "./ui/spinner";

/** The app rail is global, so it shows the environment the client is anchored to. */
function useRailEnvironmentId(): EnvironmentId | null {
  const primary = usePrimaryEnvironmentId();
  const { environments } = useEnvironments();
  return primary ?? environments[0]?.environmentId ?? null;
}

const expiryTime = (expiresAt: number) =>
  new Date(expiresAt).toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit" });

function AccountAvatar({ view }: { readonly view: RailAccountView }) {
  if (view.avatarUrl !== null) {
    return (
      <img
        alt=""
        aria-hidden
        className="size-6 rounded-full object-cover"
        referrerPolicy="no-referrer"
        src={view.avatarUrl}
      />
    );
  }
  if (view.login !== null) {
    return (
      <span
        aria-hidden
        className="flex size-6 items-center justify-center rounded-full bg-secondary text-2xs font-medium uppercase"
      >
        {view.login.slice(0, 1)}
      </span>
    );
  }
  return <UserRoundIcon aria-hidden className="size-5" />;
}

function AccountRow({ account }: { readonly account: GitHubAccount }) {
  return (
    <li className="flex min-w-0 items-center justify-between gap-2">
      <span className="min-w-0 truncate">
        <span className="font-medium">@{account.account}</span>{" "}
        <span className="text-muted-foreground">{account.host}</span>
      </span>
      {account.active ? (
        <span className="shrink-0 text-2xs text-muted-foreground">
          <T>Active</T>
        </span>
      ) : null}
    </li>
  );
}

function SettingsLink({ onNavigate }: { readonly onNavigate: () => void }) {
  return (
    <PopoverClose render={<Button size="sm" variant="outline" />} onClick={onNavigate}>
      <T>Open Settings</T>
    </PopoverClose>
  );
}

function SignedOutContent({
  view,
  error,
  checking,
  environmentId,
  onNavigate,
  onSignedIn,
  offersAppSignIn,
  host,
}: {
  readonly view: RailAccountView;
  readonly error: string | null;
  readonly checking: boolean;
  readonly environmentId: EnvironmentId;
  readonly onNavigate: () => void;
  readonly onSignedIn: () => void;
  readonly offersAppSignIn: boolean;
  readonly host: string;
}) {
  const gt = useGT();
  const { canSignIn, state, signIn, cancel } = useSourceControlSignIn({
    environmentId,
    provider: GITHUB_SOURCE_CONTROL_KIND,
    host,
    onSignedIn,
  });
  const { copyToClipboard, isCopied } = useCopyToClipboard({
    timeout: 1500,
    target: {
      target: "sign-in code",
      unavailableMessage: msg("Clipboard API is unavailable while copying sign-in code."),
      failureMessage: msg("Failed to copy sign-in code to the clipboard."),
    },
  });

  if (checking) {
    return (
      <div className="w-64 text-xs text-muted-foreground">
        <T>Checking GitHub…</T>
      </div>
    );
  }

  const waiting = state.status === "waiting" ? state.prompt : null;

  return (
    <div className="grid w-72 gap-3">
      <PopoverTitle>
        <T>Not signed in to GitHub</T>
      </PopoverTitle>
      {view.detail === null ? null : <p className="text-xs text-muted-foreground">{view.detail}</p>}
      {error === null ? null : <p className="text-xs text-muted-foreground">{error}</p>}

      {offersAppSignIn ? (
        waiting === null ? (
          <>
            <p className="text-xs leading-relaxed text-muted-foreground">
              <T>A far higher GitHub API rate limit than a personal token or gh login.</T>
            </p>
            {state.status === "failed" ? (
              <p role="alert" className="text-xs text-destructive">
                {state.message}
              </p>
            ) : null}
            <Button
              size="sm"
              disabled={!canSignIn || state.status === "starting"}
              onClick={() => void signIn()}
            >
              {state.status === "starting" ? <Spinner /> : null}
              {state.status === "failed" ? gt("Try again") : gt("Sign in with GitHub")}
            </Button>
          </>
        ) : (
          <div className="grid gap-3 rounded-lg border border-border bg-muted/40 p-3">
            <p className="text-xs text-muted-foreground">
              <T>Approve the app on GitHub to finish signing in.</T>
            </p>
            <div className="flex items-center gap-2">
              <SourceControlDeviceCode code={waiting.userCode} />
              <Button
                size="icon-xs"
                variant="ghost"
                aria-label={gt("Copy code")}
                onClick={() => copyToClipboard(waiting.userCode, undefined)}
              >
                {isCopied ? <CheckIcon className="size-3.5" /> : <CopyIcon className="size-3.5" />}
              </Button>
            </div>
            <Button
              size="sm"
              render={
                <a href={waiting.verificationUri} target="_blank" rel="noreferrer noopener" />
              }
              onClick={() => copyToClipboard(waiting.userCode, undefined)}
            >
              <T>Copy code &amp; open GitHub</T>
              <ExternalLinkIcon aria-hidden className="size-3.5" />
            </Button>
            <div className="flex items-center justify-between gap-2">
              <p className="flex items-center gap-1.5 text-2xs text-muted-foreground">
                <span aria-hidden className="size-1.5 rounded-full bg-warning" />
                <T>
                  Waiting for approval · code expires at <Var>{expiryTime(waiting.expiresAt)}</Var>
                </T>
              </p>
              <Button size="xs" variant="ghost" onClick={cancel}>
                <T>Cancel</T>
              </Button>
            </div>
          </div>
        )
      ) : (
        <>
          <p className="text-xs leading-relaxed text-muted-foreground">
            <T>
              Run <code className="rounded bg-muted px-1 py-px text-2xs">gh auth login</code> on the
              server host, or add a token in Settings → Source control &amp; issues.
            </T>
          </p>
          <SettingsLink onNavigate={onNavigate} />
        </>
      )}
    </div>
  );
}

function SignedInContent({
  view,
  environmentId,
  onNavigate,
  onSignedOut,
}: {
  readonly view: RailAccountView;
  readonly environmentId: EnvironmentId;
  readonly onNavigate: () => void;
  readonly onSignedOut: () => void;
}) {
  const appSignIn = githubAppSignIn();
  const host = view.host ?? appSignIn?.hosts[0] ?? "github.com";
  const canSignOut = useAtomValue(sourceControlEnvironment.signOut.permissionAtom(environmentId));
  const signOutRequest = useAtomCommand(sourceControlEnvironment.signOut, {
    reportFailure: false,
  });
  const [signOutState, setSignOutState] = useState<
    | { readonly status: "idle" }
    | { readonly status: "signing-out" }
    | { readonly status: "failed"; readonly message: string }
  >({ status: "idle" });

  const signOut = async () => {
    setSignOutState({ status: "signing-out" });
    const result = await signOutRequest({
      environmentId,
      input: { provider: GITHUB_SOURCE_CONTROL_KIND, host },
    });
    if (result._tag === "Success") {
      setSignOutState({ status: "idle" });
      onSignedOut();
      return;
    }
    // An interrupted command is not a failure the user asked about.
    setSignOutState(
      isAtomCommandInterrupted(result)
        ? { status: "idle" }
        : {
            status: "failed",
            message:
              thrownErrorMessage(squashAtomCommandFailure(result), m) ??
              m(msg("An error occurred.")),
          },
    );
  };

  return (
    <div className="grid w-72 gap-3">
      <div className="flex min-w-0 items-center gap-2.5">
        <AccountAvatar view={view} />
        <div className="min-w-0">
          {view.login === null ? (
            <PopoverTitle>
              <T>Signed in to GitHub</T>
            </PopoverTitle>
          ) : (
            <PopoverTitle>
              <T>
                Signed in as <Var>{`@${view.login}`}</Var>
              </T>
            </PopoverTitle>
          )}
          {view.host === null ? null : (
            <p className="truncate text-xs text-muted-foreground">
              <T>
                Host: <Var>{view.host}</Var>
              </T>
            </p>
          )}
        </div>
      </div>
      {view.detail === null ? null : (
        <p className="text-xs leading-relaxed text-muted-foreground">{view.detail}</p>
      )}
      {view.accounts.length > 1 ? (
        <div className="grid gap-1">
          <p className="text-2xs font-medium text-muted-foreground">
            <T>Connected accounts</T>
          </p>
          <ul className="grid gap-1 text-xs">
            {view.accounts.map((account) => (
              <AccountRow account={account} key={`${account.host}:${account.account}`} />
            ))}
          </ul>
        </div>
      ) : null}
      {signOutState.status === "failed" ? (
        <p role="alert" className="text-xs text-destructive">
          {signOutState.message}
        </p>
      ) : null}
      <div className="flex items-center justify-between gap-2">
        <Button
          size="xs"
          variant="outline"
          disabled={!canSignOut || signOutState.status === "signing-out"}
          onClick={() => void signOut()}
        >
          {signOutState.status === "signing-out" ? <Spinner /> : null}
          <T>Sign out</T>
        </Button>
        {appSignIn === null ? null : (
          <InlineButton
            render={<a href={appSignIn.revokeUrl} target="_blank" rel="noreferrer noopener" />}
            onClick={(event) => event.stopPropagation()}
          >
            <T>Manage on GitHub</T>
            <ExternalLinkIcon aria-hidden className="size-3" />
          </InlineButton>
        )}
      </div>
      <SettingsLink onNavigate={onNavigate} />
    </div>
  );
}

function AppRailAccountMenu({ environmentId }: { readonly environmentId: EnvironmentId }) {
  const gt = useGT();
  const navigate = useNavigate();
  const discovery = useEnvironmentQuery(
    sourceControlEnvironment.discovery({ environmentId, input: {} }),
  );
  const item = githubProvider(discovery.data);
  const view = railAccountView(item);
  const appSignIn = githubAppSignIn();
  const openSettings = () => void navigate({ to: "/settings/source-control" });

  return (
    <Popover>
      <PopoverTrigger
        render={
          <Button
            aria-label={gt("GitHub account")}
            className="relative size-10"
            size="icon"
            variant="ghost"
          />
        }
      >
        <AccountAvatar view={view} />
      </PopoverTrigger>
      <PopoverPopup align="start" side="right" sideOffset={8}>
        {view.connected ? (
          <SignedInContent
            environmentId={environmentId}
            onNavigate={openSettings}
            onSignedOut={discovery.refresh}
            view={view}
          />
        ) : (
          <SignedOutContent
            checking={discovery.isPending && discovery.data === null}
            environmentId={environmentId}
            error={discovery.error}
            host={appSignIn?.hosts[0] ?? "github.com"}
            offersAppSignIn={item?.appSignIn === true && appSignIn !== null}
            onNavigate={openSettings}
            onSignedIn={discovery.refresh}
            view={view}
          />
        )}
      </PopoverPopup>
    </Popover>
  );
}

export function AppRailAccountButton() {
  const environmentId = useRailEnvironmentId();
  if (environmentId === null) return null;
  return <AppRailAccountMenu environmentId={environmentId} />;
}

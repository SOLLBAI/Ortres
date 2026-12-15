import type { EnvironmentId } from "@ortres/contracts";
import {
  readHostCredentialSettings,
  type SourceControlAppSignIn,
  type SourceControlDefinition,
} from "@ortres/client-runtime/source-control-clients";
import { msg, T, useGT, Var } from "gt-react";
import { CheckIcon, ExternalLinkIcon, CopyIcon } from "lucide-react";
import type { ReactNode } from "react";

import { T3AppIcon } from "~/components/T3AppIcon";
import { useCopyToClipboard } from "~/hooks/useCopyToClipboard";
import { useEnvironmentSettings } from "../../hooks/useSettings";
import { cn } from "../../lib/utils";
import { serverEnvironment } from "../../state/server";
import { useAtomCommand } from "../../state/use-atom-command";
import { SourceControlDeviceCode, useSourceControlSignIn } from "../sourceControlSignIn";
import { Button, InlineButton } from "../ui/button";
import { Spinner } from "../ui/spinner";
import { RedactedSensitiveText } from "./RedactedSensitiveText";

const expiryTime = (expiresAt: number) =>
  new Date(expiresAt).toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit" });

function ExternalLink(props: { readonly href: string; readonly children: ReactNode }) {
  return (
    <InlineButton render={<a href={props.href} target="_blank" rel="noreferrer noopener" />}>
      {props.children}
      <ExternalLinkIcon aria-hidden className="size-3" />
    </InlineButton>
  );
}

function AppMark(props: { readonly signedIn: boolean }) {
  return (
    <div className="relative size-10 shrink-0">
      <T3AppIcon className="size-full" />
      {props.signedIn ? (
        <span className="absolute -right-1 -bottom-1 grid size-4 place-items-center rounded-full bg-success text-white ring-2 ring-card">
          <CheckIcon aria-hidden className="size-2.5" strokeWidth={3} />
        </span>
      ) : null}
    </div>
  );
}

export function SourceControlAppSignInSettings({
  environmentId,
  definition,
  appSignIn,
  account,
  onChanged,
}: {
  readonly environmentId: EnvironmentId;
  readonly definition: SourceControlDefinition;
  readonly appSignIn: SourceControlAppSignIn;
  /** The login discovery reports, which is the signed-in account when no token overrides it. */
  readonly account: string | null;
  readonly onChanged: () => void;
}) {
  const gt = useGT();
  const host = appSignIn.hosts[0] ?? "";
  const { signIns, tokens } = useEnvironmentSettings(environmentId, (settings) =>
    readHostCredentialSettings(settings, definition.kind),
  );
  const signedIn = (signIns[host] ?? "").length > 0;
  const token = tokens[host];
  // A token read from a secret provider overrides the sign-in like a saved one.
  const tokenOverrides = typeof token === "string" ? token.length > 0 : token !== undefined;
  const {
    canSignIn,
    state,
    signIn,
    cancel: cancelSignIn,
  } = useSourceControlSignIn({
    environmentId,
    provider: definition.kind,
    host,
    onSignedIn: onChanged,
  });
  const updateSettings = useAtomCommand(serverEnvironment.updateSettings, {
    label: `sign out of ${appSignIn.appName}`,
  });
  const { copyToClipboard, isCopied } = useCopyToClipboard({
    timeout: 1500,
    target: {
      target: "sign-in code",
      unavailableMessage: msg("Clipboard API is unavailable while copying sign-in code."),
      failureMessage: msg("Failed to copy sign-in code to the clipboard."),
    },
  });

  const signOut = async () => {
    const result = await updateSettings({
      environmentId,
      // Send the whole map; other hosts' redaction markers preserve their sessions.
      input: {
        patch: {
          sourceControlHosts: { [definition.kind]: { signIns: { ...signIns, [host]: "" } } },
        },
      },
    });
    if (result._tag === "Success") onChanged();
  };

  const waiting = !signedIn && state.status === "waiting" ? state.prompt : null;

  let subtitle: ReactNode;
  let action: ReactNode;
  if (signedIn) {
    subtitle =
      account !== null && !tokenOverrides ? (
        <span className="flex min-w-0 items-center gap-1">
          <T>
            Signed in as
            <RedactedSensitiveText
              value={account}
              ariaLabel={gt("Signed-in GitHub account")}
              revealTooltip={gt("Show account")}
              hideTooltip={gt("Hide account")}
            />
          </T>
        </span>
      ) : tokenOverrides ? (
        gt("Signed in, but the token saved below is used while it can be read.")
      ) : (
        gt("Signed in")
      );
    action = (
      <Button size="xs" variant="outline" disabled={!canSignIn} onClick={() => void signOut()}>
        <T>Sign out</T>
      </Button>
    );
  } else if (waiting !== null) {
    subtitle = gt("Approve the app on GitHub to finish signing in.");
    action = (
      <Button
        size="xs"
        variant="ghost"
        onClick={() => {
          cancelSignIn();
        }}
      >
        <T>Cancel</T>
      </Button>
    );
  } else {
    subtitle = gt("A far higher GitHub API rate limit than a personal token or gh login.");
    action = (
      <Button
        size="xs"
        disabled={!canSignIn || state.status === "starting"}
        onClick={() => void signIn()}
      >
        {state.status === "starting" ? <Spinner /> : null}
        {state.status === "failed" ? gt("Try again") : gt("Sign in with GitHub")}
      </Button>
    );
  }

  return (
    <div
      className={cn(
        "overflow-hidden rounded-xl border bg-card",
        state.status === "failed" && !signedIn ? "border-destructive/40" : "border-border",
      )}
    >
      <div className="flex items-center gap-3 p-3">
        <AppMark signedIn={signedIn} />
        <div className="min-w-0 flex-1 space-y-0.5">
          <p className="text-sm font-medium text-foreground">{appSignIn.appName}</p>
          <div className="text-xs text-muted-foreground">{subtitle}</div>
        </div>
        <div className="shrink-0">{action}</div>
      </div>

      {waiting !== null ? (
        <div className="grid gap-4 border-t border-border bg-muted/40 px-3 py-4 sm:grid-cols-[auto_1fr] sm:items-center sm:gap-6">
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
          <div className="grid gap-2 sm:justify-items-end">
            <Button
              size="sm"
              render={
                <a href={waiting.verificationUri} target="_blank" rel="noreferrer noopener" />
              }
              onClick={() => copyToClipboard(waiting.userCode, undefined)}
            >
              <T>Copy code & open GitHub</T>
              <ExternalLinkIcon aria-hidden className="size-3.5" />
            </Button>
            <p className="flex items-center gap-1.5 text-xs text-muted-foreground">
              <span aria-hidden className="size-1.5 rounded-full bg-warning" />
              <T>
                Waiting for approval · code expires at <Var>{expiryTime(waiting.expiresAt)}</Var>
              </T>
            </p>
          </div>
        </div>
      ) : null}

      {signedIn ? (
        <div className="flex flex-wrap items-center gap-x-3 gap-y-1 border-t border-border bg-muted/40 px-3 py-2 text-xs text-muted-foreground">
          <span className="min-w-0 flex-1">
            <T>Reaches repositories in accounts and organizations that installed the app.</T>
          </span>
          <ExternalLink href={appSignIn.installUrl}>
            <T>Install on an organization</T>
          </ExternalLink>
          <ExternalLink href={appSignIn.revokeUrl}>
            <T>Manage on GitHub</T>
          </ExternalLink>
        </div>
      ) : null}

      {state.status === "failed" && !signedIn ? (
        <p
          role="alert"
          className="border-t border-destructive/20 bg-destructive/5 px-3 py-2 text-xs text-destructive"
        >
          {state.message}
        </p>
      ) : null}
    </div>
  );
}

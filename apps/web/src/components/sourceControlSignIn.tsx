import { thrownErrorMessage } from "@ortres/client-runtime/errors";
import type {
  EnvironmentId,
  SourceControlProviderKind,
  SourceControlSignInPrompt,
} from "@ortres/contracts";
import { useAtomValue } from "@effect/atom-react";
import * as Cause from "effect/Cause";
import { useState } from "react";

import { m } from "../i18n/messages";
import { sourceControlEnvironment } from "../state/sourceControl";
import { useAtomCommand } from "../state/use-atom-command";

export type SourceControlSignInState =
  | { readonly status: "idle" }
  | { readonly status: "starting" }
  | { readonly status: "waiting"; readonly prompt: SourceControlSignInPrompt }
  | { readonly status: "failed"; readonly message: string };

export function sourceControlSignInFailureMessage(cause: Cause.Cause<unknown>): string {
  const error = Cause.squash(cause);
  return error instanceof Error ? (thrownErrorMessage(error, m) ?? error.message) : String(error);
}

/**
 * The app sign-in state machine shared by Settings and the rail account popover. A prompt holds
 * the device code the user approves on the host; the wait is unscheduled because it waits on them.
 */
export function useSourceControlSignIn({
  environmentId,
  provider,
  host,
  onSignedIn,
}: {
  readonly environmentId: EnvironmentId;
  readonly provider: SourceControlProviderKind;
  readonly host: string;
  readonly onSignedIn: () => void;
}) {
  const canSignIn = useAtomValue(
    sourceControlEnvironment.startSignIn.permissionAtom(environmentId),
  );
  const start = useAtomCommand(sourceControlEnvironment.startSignIn, { reportFailure: false });
  const wait = useAtomCommand(sourceControlEnvironment.waitForSignIn, { reportFailure: false });
  const cancelRequest = useAtomCommand(sourceControlEnvironment.cancelSignIn, {
    reportFailure: false,
  });
  const [state, setState] = useState<SourceControlSignInState>({ status: "idle" });

  const signIn = async () => {
    setState({ status: "starting" });
    const input = { provider, host };
    const started = await start({ environmentId, input });
    if (started._tag !== "Success") {
      setState({ status: "failed", message: sourceControlSignInFailureMessage(started.cause) });
      return;
    }
    const prompt = started.value;
    setState({ status: "waiting", prompt });
    const finished = await wait({ environmentId, input });
    // A newer attempt or a cancel owns the state by now.
    setState((current) => {
      if (current.status !== "waiting" || current.prompt !== prompt) return current;
      return finished._tag === "Success"
        ? { status: "idle" }
        : { status: "failed", message: sourceControlSignInFailureMessage(finished.cause) };
    });
    if (finished._tag === "Success") onSignedIn();
  };

  const cancel = () => {
    setState({ status: "idle" });
    void cancelRequest({ environmentId, input: { provider, host } });
  };

  return { canSignIn, state, signIn, cancel };
}

/** The device code, one cell per character, as the host prints it. */
export function SourceControlDeviceCode({ code }: { readonly code: string }) {
  return (
    <div className="flex items-center gap-1 font-mono text-lg font-medium">
      <span className="sr-only">{code}</span>
      {Array.from(code, (char, index) =>
        char === "-" ? (
          <span key={index} aria-hidden className="px-0.5 text-muted-foreground">
            –
          </span>
        ) : (
          <span
            key={index}
            aria-hidden
            className="grid h-10 w-8 place-items-center rounded-md border border-border bg-background shadow-xs"
          >
            {char}
          </span>
        ),
      )}
    </div>
  );
}

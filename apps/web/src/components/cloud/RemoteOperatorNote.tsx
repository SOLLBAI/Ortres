import { T, useGT } from "gt-react";

import { cn } from "~/lib/utils";
import { resolveCloudPublicConfig } from "../../cloud/publicConfig";
import { configuredHostedAppUrl } from "../../hostedPairing";
import { PRIVACY_POLICY_URL } from "../../legalLinks";
import { remoteOperator } from "./remoteOperator";

/** Whose servers Ortres Connect uses, shown before the user signs in or links. */
export function ConnectOperatorNote({ className }: { readonly className?: string }) {
  const gt = useGT();
  const { relayUrl } = resolveCloudPublicConfig();
  if (relayUrl === null) return null;
  const { host, t3Tools } = remoteOperator(relayUrl);
  return (
    <Note className={className}>
      {t3Tools
        ? gt(
            "Ortres Connect uses a relay and tunnels run by T3 Tools, Inc. Local network, Tailscale and SSH connections don't use them.",
          )
        : gt(
            "Ortres Connect uses the relay at {host}. Local network, Tailscale and SSH connections don't use it.",
            { host },
          )}
    </Note>
  );
}

/** Which pairing links open on a hosted page, and whose it is. */
export function PairingPageNote({ className }: { readonly className?: string }) {
  const gt = useGT();
  const { host, t3Tools } = remoteOperator(configuredHostedAppUrl());
  return (
    <Note className={className}>
      {t3Tools
        ? gt(
            "HTTPS pairing links open a page on {host}, run by T3 Tools, Inc. Plain HTTP links, such as local network ones, and SSH don't use it.",
            { host },
          )
        : gt(
            "HTTPS pairing links open a page on {host}. Plain HTTP links, such as local network ones, and SSH don't use it.",
            { host },
          )}
    </Note>
  );
}

function Note({
  className,
  children,
}: {
  readonly className: string | undefined;
  readonly children: string;
}) {
  return (
    <p className={cn("text-xs text-muted-foreground", className)}>
      {children}{" "}
      <a
        href={PRIVACY_POLICY_URL}
        target="_blank"
        rel="noreferrer"
        className="underline underline-offset-2 hover:text-foreground"
      >
        <T>More info</T>
      </a>
    </p>
  );
}

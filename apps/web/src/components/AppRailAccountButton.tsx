import type { EnvironmentId } from "@ortres/contracts";
import { useNavigate } from "@tanstack/react-router";
import { UserRoundIcon } from "lucide-react";
import { T, useGT, Var } from "gt-react";

import { useEnvironmentQuery } from "../state/query";
import { sourceControlEnvironment } from "../state/sourceControl";
import { useEnvironments, usePrimaryEnvironmentId } from "../state/environments";
import {
  githubProvider,
  railAccountView,
  type GitHubAccount,
  type RailAccountView,
} from "./appRailAccount.logic";
import { Button } from "./ui/button";
import { Popover, PopoverClose, PopoverPopup, PopoverTitle, PopoverTrigger } from "./ui/popover";

/** The app rail is global, so it shows the environment the client is anchored to. */
function useRailEnvironmentId(): EnvironmentId | null {
  const primary = usePrimaryEnvironmentId();
  const { environments } = useEnvironments();
  return primary ?? environments[0]?.environmentId ?? null;
}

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

function AccountMenuContent({
  view,
  error,
  checking,
  onNavigate,
}: {
  readonly view: RailAccountView;
  readonly error: string | null;
  readonly checking: boolean;
  readonly onNavigate: () => void;
}) {
  if (checking) {
    return (
      <div className="w-64 text-xs text-muted-foreground">
        <T>Checking GitHub…</T>
      </div>
    );
  }
  if (!view.connected) {
    return (
      <div className="grid w-72 gap-3">
        <PopoverTitle>
          <T>Not signed in to GitHub</T>
        </PopoverTitle>
        {view.detail === null ? null : (
          <p className="text-xs text-muted-foreground">{view.detail}</p>
        )}
        {error === null ? null : <p className="text-xs text-muted-foreground">{error}</p>}
        <p className="text-xs leading-relaxed text-muted-foreground">
          <T>
            Run <code className="rounded bg-muted px-1 py-px text-2xs">gh auth login</code> on the
            server host, or add a token in Settings → Source control &amp; issues.
          </T>
        </p>
        <SettingsLink onNavigate={onNavigate} />
      </div>
    );
  }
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
      <SettingsLink onNavigate={onNavigate} />
    </div>
  );
}

function AppRailAccountMenu({ environmentId }: { readonly environmentId: EnvironmentId | null }) {
  const gt = useGT();
  const navigate = useNavigate();
  const discovery = useEnvironmentQuery(
    environmentId === null
      ? null
      : sourceControlEnvironment.discovery({ environmentId, input: {} }),
  );
  const view = railAccountView(githubProvider(discovery.data));
  const checking = discovery.isPending && discovery.data === null;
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
        <AccountMenuContent
          checking={checking}
          error={discovery.error}
          onNavigate={openSettings}
          view={view}
        />
      </PopoverPopup>
    </Popover>
  );
}

export function AppRailAccountButton() {
  return <AppRailAccountMenu environmentId={useRailEnvironmentId()} />;
}

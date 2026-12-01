import {
  readHostCredentialSettings,
  sourceControlClients,
  type SourceControlAppSignIn,
  type SourceControlDefinition,
} from "@t3tools/client-runtime/source-control-clients";
import {
  isAtomCommandInterrupted,
  squashAtomCommandFailure,
} from "@t3tools/client-runtime/state/runtime";
import { thrownErrorMessage } from "@t3tools/client-runtime/errors";
import {
  SourceControlProviderKind,
  type EnvironmentId,
  type SourceControlAppRepository,
} from "@t3tools/contracts";
import { useAtomValue } from "@effect/atom-react";
import * as Option from "effect/Option";
import { ExternalLinkIcon } from "lucide-react";
import { T, useGT, Var } from "gt-react";
import { useState } from "react";

import { m } from "~/i18n/messages";
import { useEnvironmentSettings } from "~/hooks/useSettings";
import { serverEnvironment } from "~/state/server";
import { sourceControlEnvironment } from "~/state/sourceControl";
import { useEnvironmentQuery } from "~/state/query";
import { useAtomCommand } from "~/state/use-atom-command";
import { SourceControlAppSignInSettings } from "../settings/SourceControlAppSignInSettings";
import { SourceControlIconArtwork } from "../SourceControlIconArtwork";
import { PullRequestGlyph } from "./pullRequestIcons";
import { Alert, AlertDescription } from "../ui/alert";
import { Badge } from "../ui/badge";
import { Button, InlineButton } from "../ui/button";
import { Checkbox } from "../ui/checkbox";
import {
  Dialog,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogPanel,
  DialogPopup,
  DialogTitle,
} from "../ui/dialog";
import { Skeleton } from "../ui/skeleton";
import { Spinner } from "../ui/spinner";
import {
  allGitHubRepositoryNames,
  groupGitHubRepositories,
  isGitHubRepositoryAuthorized,
  setGitHubRepositoryAuthorized,
} from "./GitHubRepositoryAccess.logic";

const EMPTY_AUTHORIZED: ReadonlyArray<string> = [];

function githubDefinition(): {
  readonly definition: SourceControlDefinition;
  readonly appSignIn: SourceControlAppSignIn;
} | null {
  const definition = sourceControlClients.find("github");
  const appSignIn = definition?.credentials?.appSignIn;
  return definition === undefined || appSignIn === undefined ? null : { definition, appSignIn };
}

/**
 * GitHub App access is explicit: sign in on the Pull requests page, then choose the repositories
 * M3 Code may read. A saved token or CLI login is not affected.
 */
export function GitHubRepositoryAccess({
  environmentId,
  onChanged,
  variant = "toolbar",
}: {
  readonly environmentId: EnvironmentId;
  readonly onChanged: () => void;
  readonly variant?: "toolbar" | "inline";
}) {
  const gt = useGT();
  const resolved = githubDefinition();
  const [open, setOpen] = useState(false);
  const [saving, setSaving] = useState(false);
  const [saveError, setSaveError] = useState<string | null>(null);
  const discovery = useEnvironmentQuery(
    sourceControlEnvironment.discovery({ environmentId, input: {} }),
    m,
  );
  const githubItem = discovery.data?.sourceControlProviders.find(
    (item) => item.kind === "github" && item.appSignIn === true,
  );
  const host = resolved?.appSignIn?.hosts[0] ?? "github.com";
  const credentials = useEnvironmentSettings(environmentId, (settings) =>
    readHostCredentialSettings(settings, "github"),
  );
  const authorized = useEnvironmentSettings(
    environmentId,
    (settings) => settings.sourceControlAuthorizedRepositories[host] ?? EMPTY_AUTHORIZED,
  );
  const signedIn = (credentials.signIns[host] ?? "").length > 0;
  const canUpdate = useAtomValue(serverEnvironment.updateSettings.permissionAtom(environmentId));
  const updateSettings = useAtomCommand(serverEnvironment.updateSettings, {
    label: "save GitHub repository access",
  });
  const repositories = useEnvironmentQuery(
    open && signedIn
      ? sourceControlEnvironment.appRepositories({
          environmentId,
          input: { provider: SourceControlProviderKind.make("github"), host },
        })
      : null,
    m,
  );

  if (resolved === null || githubItem === undefined) return null;

  const definition = resolved.definition;
  const appSignIn = resolved.appSignIn;
  const account = Option.getOrNull(githubItem.auth.account);

  const changed = () => {
    setSaveError(null);
    repositories.refresh();
    discovery.refresh();
    onChanged();
  };

  const save = async (next: ReadonlyArray<string>) => {
    setSaving(true);
    setSaveError(null);
    const result = await updateSettings({
      environmentId,
      input: {
        patch: { sourceControlAuthorizedRepositories: { [host]: next } },
      },
    });
    setSaving(false);
    if (result._tag === "Success") {
      changed();
      return;
    }
    if (!isAtomCommandInterrupted(result)) {
      setSaveError(
        thrownErrorMessage(squashAtomCommandFailure(result), m) ??
          gt("Could not save repository access."),
      );
    }
  };

  const toggle = (repository: string, allowed: boolean) => {
    if (!canUpdate || saving) return;
    void save(setGitHubRepositoryAuthorized(authorized, repository, allowed));
  };

  const trigger = (
    <Button
      size="sm"
      variant={variant === "inline" ? "default" : "outline"}
      disabled={discovery.isPending && discovery.data === null}
      onClick={() => setOpen(true)}
      aria-label={signedIn ? gt("GitHub repositories") : gt("Sign in to GitHub")}
    >
      {discovery.isPending && discovery.data === null ? (
        <Spinner aria-hidden />
      ) : definition.icon === null ? (
        <PullRequestGlyph.pullRequest aria-hidden className="size-4" />
      ) : (
        <SourceControlIconArtwork icon={definition.icon} aria-hidden className="size-4" />
      )}
      <span>{signedIn ? gt("GitHub repositories") : gt("Sign in to GitHub")}</span>
      {authorized.length > 0 ? (
        <Badge size="sm" variant="secondary">
          {authorized.length}
        </Badge>
      ) : null}
    </Button>
  );

  const body = (
    <>
      <SourceControlAppSignInSettings
        environmentId={environmentId}
        definition={definition}
        appSignIn={appSignIn}
        account={account}
        onChanged={changed}
      />
      {signedIn ? (
        <div className="grid gap-3">
          {repositories.isPending && repositories.data === null ? (
            <div className="grid gap-2 rounded-xl border bg-card p-3">
              <Skeleton shape="pill" className="h-4 w-36" />
              <Skeleton shape="pill" className="h-9 w-full" />
              <Skeleton shape="pill" className="h-9 w-full" />
              <Skeleton shape="pill" className="h-9 w-full" />
            </div>
          ) : repositories.error !== null ? (
            <Alert variant="error">
              <AlertDescription>{repositories.error}</AlertDescription>
              <Button size="xs" variant="outline" onClick={repositories.refresh}>
                <T>Retry</T>
              </Button>
            </Alert>
          ) : (repositories.data?.repositories.length ?? 0) === 0 ? (
            <Alert>
              <div className="min-w-0 flex-1">
                <p className="font-medium text-foreground">
                  <T>No repositories are available</T>
                </p>
                <p className="mt-0.5 text-muted-foreground">
                  <T>
                    Install <Var>{appSignIn.appName}</Var> on an account or organization, then
                    reload this list.
                  </T>
                </p>
              </div>
              <InlineButton
                render={<a href={appSignIn.installUrl} target="_blank" rel="noreferrer noopener" />}
              >
                <T>Install</T>
                <ExternalLinkIcon aria-hidden className="size-3" />
              </InlineButton>
              <Button size="xs" variant="outline" onClick={repositories.refresh}>
                <T>Reload</T>
              </Button>
            </Alert>
          ) : (
            <RepositorySelection
              repositories={repositories.data?.repositories ?? []}
              authorized={authorized}
              disabled={!canUpdate || saving}
              onToggle={toggle}
              onSelectAll={() =>
                void save(allGitHubRepositoryNames(repositories.data?.repositories ?? []))
              }
              onClear={() => void save([])}
            />
          )}
          {saveError !== null ? (
            <p role="alert" className="text-xs text-destructive">
              {saveError}
            </p>
          ) : null}
        </div>
      ) : (
        <p className="text-xs text-muted-foreground">
          <T>Sign in with GitHub to list the repositories this account can reach.</T>
        </p>
      )}
    </>
  );

  return (
    <>
      {trigger}
      <Dialog
        open={open}
        onOpenChange={(next) => {
          setOpen(next);
          if (!next) setSaveError(null);
        }}
      >
        <DialogPopup className="sm:max-w-2xl">
          <DialogHeader>
            <DialogTitle>
              <T>GitHub repositories</T>
            </DialogTitle>
            <DialogDescription>
              <T>
                Choose the repositories M3 Code may read pull requests from. Only checked
                repositories are read, and a repository needs a project in this workspace to show
                its pull requests.
              </T>
            </DialogDescription>
          </DialogHeader>
          <DialogPanel>{body}</DialogPanel>
          <DialogFooter>
            <Button variant="outline" onClick={() => setOpen(false)}>
              <T>Done</T>
            </Button>
          </DialogFooter>
        </DialogPopup>
      </Dialog>
    </>
  );
}

function RepositorySelection({
  repositories,
  authorized,
  disabled,
  onToggle,
  onSelectAll,
  onClear,
}: {
  readonly repositories: ReadonlyArray<SourceControlAppRepository>;
  readonly authorized: ReadonlyArray<string>;
  readonly disabled: boolean;
  readonly onToggle: (repository: string, allowed: boolean) => void;
  readonly onSelectAll: () => void;
  readonly onClear: () => void;
}) {
  const gt = useGT();
  const groups = groupGitHubRepositories(repositories);
  return (
    <div className="overflow-hidden rounded-xl border bg-card">
      <div className="flex flex-wrap items-start justify-between gap-2 border-b border-border px-3 py-2.5">
        <div className="min-w-0">
          <p className="text-sm font-medium text-foreground">
            <T>Selected repositories</T>
          </p>
          <p className="text-xs text-muted-foreground">
            <T>Two or more repositories can be connected at once.</T>
          </p>
        </div>
        <div className="flex shrink-0 items-center gap-1">
          <Button
            size="xs"
            variant="ghost"
            disabled={disabled}
            onClick={onSelectAll}
            aria-label={gt("Select all accessible repositories")}
          >
            <T>Select all</T>
          </Button>
          <Button size="xs" variant="ghost" disabled={disabled} onClick={onClear}>
            <T>Clear</T>
          </Button>
        </div>
      </div>
      <div className="max-h-72 overflow-y-auto overscroll-contain p-1.5">
        {groups.map((group) => (
          <div key={group.account}>
            <p className="px-2 pt-2 pb-1 text-2xs font-medium tracking-wide text-muted-foreground uppercase">
              {group.account}
            </p>
            {group.repositories.map((repository) => {
              const checked = isGitHubRepositoryAuthorized(authorized, repository.nameWithOwner);
              return (
                <label
                  key={repository.nameWithOwner}
                  className="flex cursor-pointer items-center gap-2.5 rounded-md px-2 py-2 hover:bg-muted/50"
                >
                  <Checkbox
                    checked={checked}
                    disabled={disabled}
                    onCheckedChange={(next) => {
                      if (typeof next === "boolean") onToggle(repository.nameWithOwner, next);
                    }}
                  />
                  <span className="min-w-0 flex-1 truncate font-mono text-xs">
                    {repository.nameWithOwner}
                  </span>
                  {repository.private ? (
                    <Badge size="sm" variant="outline">
                      <T>Private</T>
                    </Badge>
                  ) : null}
                </label>
              );
            })}
          </div>
        ))}
      </div>
    </div>
  );
}

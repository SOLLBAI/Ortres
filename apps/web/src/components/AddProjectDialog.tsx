import {
  canCreateProjectInEnvironment,
  getAddProjectInitialQuery,
} from "@ortres/client-runtime/operations/projects";
import { connectionStatusText } from "@ortres/client-runtime/connection";
import {
  ensureBrowseDirectoryPath,
  getBrowseParentPath,
} from "@ortres/client-runtime/state/projects";
import {
  isAtomCommandInterrupted,
  squashAtomCommandFailure,
} from "@ortres/client-runtime/state/runtime";
import {
  type DesktopDiscoveredSshHost,
  type EnvironmentId,
  resolveEnvironmentMachineKind,
} from "@ortres/contracts";
import { resolvePastedPath } from "@ortres/shared/path";
import { ChevronRightIcon, CornerLeftUpIcon, FolderIcon, TerminalIcon } from "lucide-react";
import { type KeyboardEvent, useDeferredValue, useEffect, useId, useRef, useState } from "react";
import { create } from "zustand";
import { T, useGT, Var } from "gt-react";

import { openCommandPalette } from "../commandPaletteBus";
import { connectSshEnvironment as connectSshEnvironmentAtom } from "../connection/onboarding";
import { type AddedProjectPath, useAddProjectAtPath } from "../hooks/useAddProjectAtPath";
import { useOpenProjectFolder } from "../hooks/useOpenProjectFolder";
import { cn } from "../lib/utils";
import { desktopSshHostsStateAtom } from "../state/desktopSshHosts";
import { type EnvironmentPresentation, useEnvironments } from "../state/environments";
import { filesystemEnvironment, useFilesystemReadAccess } from "../state/filesystem";
import { useEnvironmentQuery } from "../state/query";
import { useAtomCommand } from "../state/use-atom-command";
import { resolveEnvironmentOptionLabel } from "./BranchToolbar.logic";
import { getEnvironmentBrowsePlatform } from "./CommandPalette.logic";
import { ConnectionStatusDot, connectionPhaseDotClassName } from "./ConnectionStatusDot";
import { EnvironmentMachineIcon } from "./EnvironmentMachineIcon";
import { formatDesktopSshConnectionError } from "./settings/ConnectionsSettings.logic";
import { formatDesktopSshTarget, unsavedDesktopSshHosts } from "./settings/EnvironmentRow";
import { Alert, AlertDescription } from "./ui/alert";
import { Button } from "./ui/button";
import {
  Dialog,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogPanel,
  DialogPopup,
  DialogTitle,
} from "./ui/dialog";
import { Input } from "./ui/input";
import { Spinner } from "./ui/spinner";

const useAddProjectDialog = create<{
  open: boolean;
  session: number;
  options: OpenAddProjectDialogOptions;
}>(() => ({
  open: false,
  session: 0,
  options: {},
}));

export interface OpenAddProjectDialogOptions {
  /** Add on this machine only, without asking. A team adds where it already works. */
  readonly environmentId?: EnvironmentId;
  /** Runs once the project exists, before the dialog closes. */
  readonly onAdded?: (added: AddedProjectPath) => void;
  /** Open a thread in the project. A team move keeps the current chat instead. */
  readonly openThread?: boolean;
}

/** Opens the dialog that adds a project: pick a machine, then a folder on it. */
export function openAddProjectDialog() {
  openAddProjectDialogWith({});
}

/** Opens the add-project dialog with a preset machine or a callback for a team move. */
export function openAddProjectDialogWith(options: OpenAddProjectDialogOptions = {}) {
  useAddProjectDialog.setState((state) => ({
    open: true,
    session: state.session + 1,
    options,
  }));
}

function closeAddProjectDialog() {
  useAddProjectDialog.setState({ open: false });
}

export function AddProjectDialogHost() {
  const open = useAddProjectDialog((state) => state.open);
  const session = useAddProjectDialog((state) => state.session);
  const options = useAddProjectDialog((state) => state.options);
  return open ? <AddProjectDialog key={session} options={options} /> : null;
}

type Step =
  | { readonly kind: "machine"; readonly error: string | null }
  | { readonly kind: "connecting"; readonly host: DesktopDiscoveredSshHost }
  | { readonly kind: "folder"; readonly environmentId: EnvironmentId };

const EMPTY_SSH_HOSTS: ReadonlyArray<DesktopDiscoveredSshHost> = [];

function isPrimaryEnvironment(environment: EnvironmentPresentation) {
  return environment.entry.target._tag === "PrimaryConnectionTarget";
}

function environmentLabel(environment: EnvironmentPresentation) {
  return resolveEnvironmentOptionLabel({
    isPrimary: isPrimaryEnvironment(environment),
    environmentId: environment.environmentId,
    runtimeLabel: environment.label,
  });
}

function AddProjectDialog({ options }: { options: OpenAddProjectDialogOptions }) {
  const { environments } = useEnvironments();
  const hasDesktopBridge = typeof window !== "undefined" && window.desktopBridge !== undefined;
  const openProjectFolder = useOpenProjectFolder();
  // On the web with a single machine there is nothing to pick.
  const [step, setStep] = useState<Step>(() =>
    options.environmentId !== undefined
      ? { kind: "folder", environmentId: options.environmentId }
      : !hasDesktopBridge && environments.length === 1 && environments[0]
        ? { kind: "folder", environmentId: environments[0].environmentId }
        : { kind: "machine", error: null },
  );
  const connectAttempt = useRef(0);
  const connectSshEnvironment = useAtomCommand(connectSshEnvironmentAtom, {
    reportFailure: false,
  });

  /** The native picker is only for this computer; another machine uses the in-app browser. */
  const pickEnvironment = async (environmentId: EnvironmentId) => {
    const result = await openProjectFolder({
      environmentId,
      ...(options.openThread === undefined ? {} : { openThread: options.openThread }),
    });
    if (result.kind === "added") {
      options.onAdded?.(result);
      closeAddProjectDialog();
      return;
    }
    if (result.kind === "fallback") setStep({ kind: "folder", environmentId });
  };

  const connectHost = async (host: DesktopDiscoveredSshHost) => {
    const attempt = ++connectAttempt.current;
    setStep({ kind: "connecting", host });
    const result = await connectSshEnvironment({
      target: {
        alias: host.alias,
        hostname: host.hostname,
        username: host.username,
        port: host.port,
      },
      label: "",
    });
    if (attempt !== connectAttempt.current) return;
    if (result._tag === "Failure") {
      setStep({
        kind: "machine",
        error: isAtomCommandInterrupted(result)
          ? null
          : formatDesktopSshConnectionError(squashAtomCommandFailure(result)),
      });
      return;
    }
    setStep({ kind: "folder", environmentId: result.value });
  };

  const backToMachines = () => {
    connectAttempt.current += 1;
    setStep({ kind: "machine", error: null });
  };

  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) closeAddProjectDialog();
      }}
    >
      <DialogPopup className="sm:max-w-xl">
        {step.kind === "folder" ? (
          <FolderStep
            environment={
              environments.find((candidate) => candidate.environmentId === step.environmentId) ??
              null
            }
            onBack={options.environmentId === undefined ? backToMachines : closeAddProjectDialog}
            {...(options.onAdded === undefined ? {} : { onAdded: options.onAdded })}
            {...(options.openThread === undefined ? {} : { openThread: options.openThread })}
          />
        ) : (
          <MachineStep
            environments={environments}
            hasDesktopBridge={hasDesktopBridge}
            connectingHost={step.kind === "connecting" ? step.host : null}
            error={step.kind === "machine" ? step.error : null}
            onPickEnvironment={(environmentId) => void pickEnvironment(environmentId)}
            onPickSshHost={(host) => void connectHost(host)}
            onCancelConnect={backToMachines}
          />
        )}
      </DialogPopup>
    </Dialog>
  );
}

function MachineStep({
  environments,
  hasDesktopBridge,
  connectingHost,
  error,
  onPickEnvironment,
  onPickSshHost,
  onCancelConnect,
}: {
  environments: ReadonlyArray<EnvironmentPresentation>;
  hasDesktopBridge: boolean;
  connectingHost: DesktopDiscoveredSshHost | null;
  error: string | null;
  onPickEnvironment: (environmentId: EnvironmentId) => void;
  onPickSshHost: (host: DesktopDiscoveredSshHost) => void;
  onCancelConnect: () => void;
}) {
  const gt = useGT();
  const sshHosts = useEnvironmentQuery(hasDesktopBridge ? desktopSshHostsStateAtom : null);
  const refreshSshHosts = sshHosts.refresh;
  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- rereads ~/.ssh/config through the desktop bridge each time the machine list is shown
  useEffect(() => {
    if (hasDesktopBridge) refreshSshHosts();
  }, [hasDesktopBridge, refreshSshHosts]);
  const newSshHosts = unsavedDesktopSshHosts(sshHosts.data ?? EMPTY_SSH_HOSTS, environments);
  const sortedEnvironments = environments.toSorted((left, right) => {
    const leftPrimary = isPrimaryEnvironment(left);
    if (leftPrimary !== isPrimaryEnvironment(right)) return leftPrimary ? -1 : 1;
    return environmentLabel(left).localeCompare(environmentLabel(right));
  });

  const openOtherSources = () => {
    closeAddProjectDialog();
    openCommandPalette({ open: "add-project" });
  };

  if (connectingHost) {
    return (
      <>
        <DialogHeader>
          <DialogTitle>
            <T>
              Connecting to <Var>{connectingHost.alias}</Var>…
            </T>
          </DialogTitle>
          <DialogDescription>
            <T>
              The first time, this installs Ortres on <Var>{connectingHost.alias}</Var>. It can take
              a minute.
            </T>
          </DialogDescription>
        </DialogHeader>
        <DialogPanel>
          <div className="flex items-center gap-2 text-muted-foreground text-sm">
            <Spinner size="md" />
            <span className="truncate font-mono text-xs">
              {formatDesktopSshTarget(connectingHost)}
            </span>
          </div>
        </DialogPanel>
        <DialogFooter>
          <Button type="button" variant="outline" onClick={onCancelConnect}>
            <T>Back</T>
          </Button>
        </DialogFooter>
      </>
    );
  }

  return (
    <>
      <DialogHeader>
        <DialogTitle>
          <T>Add project</T>
        </DialogTitle>
        <DialogDescription>
          <T>Where is the project?</T>
        </DialogDescription>
      </DialogHeader>
      <DialogPanel>
        {error ? (
          <Alert variant="error">
            <AlertDescription>{error}</AlertDescription>
          </Alert>
        ) : null}
        <div className="flex max-h-80 flex-col overflow-y-auto rounded-md border">
          {sortedEnvironments.map((environment) => {
            const connected = canCreateProjectInEnvironment(environment.connection.phase);
            return (
              <PickerRow
                key={environment.environmentId}
                disabled={!connected}
                onClick={() => onPickEnvironment(environment.environmentId)}
                icon={
                  <EnvironmentMachineIcon
                    kind={resolveEnvironmentMachineKind(environment.serverConfig)}
                    className="size-4 shrink-0"
                  />
                }
                title={environmentLabel(environment)}
                detail={
                  <span className="flex min-w-0 items-center gap-1.5">
                    <ConnectionStatusDot
                      dotClassName={connectionPhaseDotClassName(environment.connection.phase)}
                    />
                    <span className="truncate">
                      {isPrimaryEnvironment(environment) && connected
                        ? gt("This computer")
                        : connectionStatusText(environment.connection)}
                    </span>
                  </span>
                }
              />
            );
          })}
          {newSshHosts.map((host) => (
            <PickerRow
              key={`ssh:${host.alias}:${formatDesktopSshTarget(host)}`}
              onClick={() => onPickSshHost(host)}
              icon={<TerminalIcon className="size-4 shrink-0" />}
              title={host.alias}
              detail={gt("SSH · {target} · not connected yet", {
                target: formatDesktopSshTarget(host),
              })}
            />
          ))}
          {hasDesktopBridge && sshHosts.isPending && sshHosts.data === null ? (
            <div className="flex items-center gap-2 px-3 py-2 text-muted-foreground text-xs">
              <Spinner size="xs" />
              <T>Reading SSH hosts…</T>
            </div>
          ) : null}
        </div>
        {hasDesktopBridge ? (
          <p className="text-muted-foreground text-xs">
            <T>SSH hosts come from ~/.ssh/config. Picking one connects it.</T>
          </p>
        ) : null}
      </DialogPanel>
      <DialogFooter>
        <Button type="button" variant="ghost" onClick={openOtherSources}>
          <T>Clone or create new…</T>
        </Button>
        <Button type="button" variant="outline" onClick={closeAddProjectDialog}>
          <T>Cancel</T>
        </Button>
      </DialogFooter>
    </>
  );
}

function PickerRow({
  icon,
  title,
  detail,
  disabled = false,
  highlighted = false,
  onClick,
}: {
  icon: React.ReactNode;
  title: React.ReactNode;
  detail?: React.ReactNode;
  disabled?: boolean;
  highlighted?: boolean;
  onClick: () => void;
}) {
  return (
    <button
      type="button"
      disabled={disabled}
      onClick={onClick}
      data-highlighted={highlighted || undefined}
      className="flex w-full cursor-pointer items-center gap-2.5 px-3 py-2 text-left text-sm not-last:border-b hover:bg-accent focus-visible:bg-accent focus-visible:outline-none disabled:cursor-not-allowed disabled:opacity-64 data-highlighted:bg-accent"
    >
      {icon}
      <span className="flex min-w-0 flex-1 flex-col">
        <span className="truncate font-medium">{title}</span>
        {detail ? <span className="truncate text-muted-foreground text-xs">{detail}</span> : null}
      </span>
      <ChevronRightIcon className="size-3.5 shrink-0 text-muted-foreground" />
    </button>
  );
}

function FolderStep({
  environment,
  onBack,
  onAdded,
  openThread = true,
}: {
  environment: EnvironmentPresentation | null;
  onBack: () => void;
  onAdded?: ((added: AddedProjectPath) => void) | undefined;
  openThread?: boolean;
}) {
  const gt = useGT();
  const id = useId();
  const environmentId = environment?.environmentId ?? null;
  const label = environment ? environmentLabel(environment) : gt("the new machine");
  const connected = canCreateProjectInEnvironment(environment?.connection.phase);
  const [pathOverride, setPathOverride] = useState<string | null>(null);
  const path =
    pathOverride ??
    getAddProjectInitialQuery(environment?.serverConfig?.settings.addProjectBaseDirectory);
  const directory = ensureBrowseDirectoryPath(useDeferredValue(path));
  const access = useFilesystemReadAccess(connected ? environmentId : null);
  const browse = useEnvironmentQuery(
    connected && environmentId !== null && access.canReadFiles && directory.length > 0
      ? filesystemEnvironment.browse({ environmentId, input: { partialPath: directory } })
      : null,
  );
  const listing = browse.data;
  const isCurrentListing = listing !== null && directory === ensureBrowseDirectoryPath(path);
  const parentPath = getBrowseParentPath(listing?.parentPath ?? path);
  const rows = [
    ...(parentPath !== null ? [{ key: "..", name: "..", target: parentPath }] : []),
    ...(listing?.entries ?? []).map((entry) => ({
      key: entry.fullPath,
      name: entry.name,
      target: ensureBrowseDirectoryPath(entry.fullPath),
    })),
  ];
  const [highlight, setHighlight] = useState<number | null>(null);
  const listRef = useRef<HTMLDivElement | null>(null);
  const [submitting, setSubmitting] = useState(false);
  const addProjectAtPath = useAddProjectAtPath();

  const goTo = (target: string) => {
    setPathOverride(target);
    setHighlight(null);
  };

  const submit = async () => {
    if (!environmentId || !connected || submitting) return;
    setSubmitting(true);
    const added = await addProjectAtPath({
      environmentId,
      // A loaded listing names the folder exactly, with "~" expanded.
      rawCwd: isCurrentListing && listing ? listing.parentPath : path.trim(),
      platform: getEnvironmentBrowsePlatform(environment?.serverConfig?.environment.platform.os),
      currentProjectCwd: null,
      ...(openThread ? {} : { openThread: false }),
    });
    if (added.added) {
      onAdded?.(added);
      closeAddProjectDialog();
    } else setSubmitting(false);
  };

  const moveHighlight = (next: number) => {
    setHighlight(next);
    listRef.current?.querySelectorAll("button")[next]?.scrollIntoView({ block: "nearest" });
  };

  const onPathKeyDown = (event: KeyboardEvent<HTMLInputElement>) => {
    if (event.nativeEvent.isComposing) return;
    if (event.key === "ArrowDown" && rows.length > 0) {
      event.preventDefault();
      moveHighlight(highlight === null ? 0 : Math.min(highlight + 1, rows.length - 1));
    } else if (event.key === "ArrowUp" && highlight !== null) {
      event.preventDefault();
      if (highlight === 0) setHighlight(null);
      else moveHighlight(highlight - 1);
    } else if (event.key === "Enter") {
      event.preventDefault();
      const row = highlight === null || event.metaKey || event.ctrlKey ? null : rows[highlight];
      if (row) goTo(row.target);
      else void submit();
    }
  };

  const body = !connected ? (
    <div className="flex items-center gap-2 text-muted-foreground text-sm">
      <Spinner size="md" />
      {environment ? connectionStatusText(environment.connection) : gt("Connecting…")}
    </div>
  ) : (
    <>
      <Input
        id={`${id}-path`}
        aria-label={gt("Folder on {label}", { label })}
        value={path}
        onChange={(event) => {
          setPathOverride(resolvePastedPath(path, event.target.value));
          setHighlight(null);
        }}
        onKeyDown={onPathKeyDown}
        spellCheck={false}
        autoComplete="off"
        autoFocus
      />
      <div ref={listRef} className="flex h-72 flex-col overflow-y-auto rounded-md border">
        {rows.map((row, index) => (
          <PickerRow
            key={row.key}
            highlighted={index === highlight}
            onClick={() => goTo(row.target)}
            icon={
              row.key === ".." ? (
                <CornerLeftUpIcon className="size-4 shrink-0 text-muted-foreground" />
              ) : (
                <FolderIcon className="size-4 shrink-0 text-muted-foreground" />
              )
            }
            title={row.name}
          />
        ))}
        <FolderListStatus
          pending={access.isPending || browse.isPending}
          error={
            access.isPending || access.canReadFiles
              ? browse.error
              : (access.error ?? gt("This connection cannot browse folders."))
          }
          empty={listing !== null && listing.entries.length === 0}
        />
      </div>
    </>
  );

  return (
    <form
      className="flex min-h-0 flex-col"
      onSubmit={(event) => {
        event.preventDefault();
        void submit();
      }}
    >
      <DialogHeader>
        <DialogTitle>
          <T>
            Add project on <Var>{label}</Var>
          </T>
        </DialogTitle>
        <DialogDescription>
          <T>Pick a folder. A missing folder is created.</T>
        </DialogDescription>
      </DialogHeader>
      <DialogPanel>{body}</DialogPanel>
      <DialogFooter>
        <Button type="button" variant="outline" onClick={onBack}>
          <T>Back</T>
        </Button>
        <Button type="submit" disabled={!connected || submitting || path.trim().length === 0}>
          {submitting ? gt("Adding…") : gt("Add project")}
        </Button>
      </DialogFooter>
    </form>
  );
}

function FolderListStatus({
  pending,
  error,
  empty,
}: {
  pending: boolean;
  error: string | null;
  empty: boolean;
}) {
  const gt = useGT();
  const message = error ?? (empty ? gt("No folders inside.") : null);
  if (!pending && message === null) return null;
  return (
    <div
      className={cn(
        "flex items-center gap-2 px-3 py-2 text-xs",
        error ? "text-destructive-foreground" : "text-muted-foreground",
      )}
    >
      {pending ? <Spinner size="xs" /> : null}
      {pending ? gt("Loading…") : message}
    </div>
  );
}

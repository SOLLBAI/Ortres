import type {
  DiscoveredHarness,
  EnvironmentId,
  HarnessDiscoveryResult,
  HarnessInstall,
  ProviderInstanceConfig,
} from "@ortres/contracts";
import {
  defaultInstanceIdForDriver,
  ProviderDriverKind,
  ProviderInstanceId,
  resolveProviderInstanceEnabled,
} from "@ortres/contracts";
import { RegistryContext } from "@effect/atom-react";
import { runAtomCommand, squashAtomCommandFailure } from "@ortres/client-runtime/state/runtime";
import { useContext, useEffect, useRef, useState } from "react";
import { T, msg, useGT } from "gt-react";

import { m } from "../../i18n/messages";

import {
  useEnvironmentSettings,
  usePersistEnvironmentProviderInstanceMutation,
} from "../../hooks/useSettings";
import { serverEnvironment } from "../../state/server";
import { Badge } from "../ui/badge";
import { Button } from "../ui/button";
import { Input } from "../ui/input";
import { RefreshIcon } from "../ui/refresh-icon";
import { Spinner } from "../ui/spinner";
import { toastManager } from "../ui/toast";
import {
  chosenExecutableInstance,
  enabledHarnessInstance,
  harnessExecutableState,
  harnessScanOnEnvironmentChange,
  readHiddenHarnesses,
  savedExecutablePath,
  writeHiddenHarnesses,
} from "./DetectedHarnessesSection.logic";
import { SettingsGroup } from "./SettingsGroup";
import { SettingsSection } from "./settingsLayout";

type ScanState =
  | { readonly status: "idle" }
  | { readonly status: "scanning" }
  | { readonly status: "done"; readonly result: HarnessDiscoveryResult }
  | { readonly status: "failed"; readonly message: string };

const INSTALL_LABELS: Record<HarnessInstall["kind"], string> = {
  cli: "CLI",
  "vscode-extension": "Extension",
  "desktop-app": "Desktop app",
  "config-folder": "Config folder",
};

const ACP_REGISTRY_DRIVER = ProviderDriverKind.make("acpRegistry");

function installLabel(install: HarnessInstall): string {
  const base = install.host ? `${install.host}` : INSTALL_LABELS[install.kind];
  return install.kind === "cli" ? `CLI · ${base}` : base;
}

function HarnessRow({
  harness,
  configured,
  canEnable,
  connectedAcp,
  canConnect,
  canManage,
  enabling,
  connecting,
  onEnable,
  onConnect,
  executableState,
  onUpdatePath,
  onDisable,
  onChooseExecutable,
  onHide,
}: {
  readonly harness: DiscoveredHarness;
  readonly configured: boolean;
  readonly canEnable: boolean;
  readonly connectedAcp: boolean;
  readonly canConnect: boolean;
  readonly canManage: boolean;
  readonly enabling: boolean;
  readonly connecting: boolean;
  readonly onEnable: (driver: ProviderDriverKind) => void;
  readonly onConnect: () => void;
  /** For an enabled or connected harness: whether this scan still sees its program. */
  readonly executableState: "ok" | "moved" | "missing";
  readonly onUpdatePath: () => void;
  readonly onDisable: () => void;
  readonly onChooseExecutable: (path: string) => void;
  readonly onHide: () => void;
}) {
  const gt = useGT();
  const driver = harness.driver;
  const acp = harness.acp;
  const [choosing, setChoosing] = useState(false);
  const [chosenPath, setChosenPath] = useState("");
  const linked = (driver !== undefined && configured) || (driver === undefined && connectedAcp);
  return (
    <div className="flex items-start gap-3 px-3 py-3 sm:px-4">
      <div className="min-w-0 flex-1">
        <div className="flex flex-wrap items-baseline gap-x-2 gap-y-0.5">
          <span className="text-sm font-medium text-foreground">{harness.name}</span>
          {harness.version === undefined ? null : (
            <span className="text-xs tabular-nums text-muted-foreground">{harness.version}</span>
          )}
        </div>
        {harness.vendor === undefined ? null : (
          <p className="text-xs text-muted-foreground">{harness.vendor}</p>
        )}
        <div className="mt-1.5 flex flex-wrap gap-1">
          {harness.installs.slice(0, 4).map((install) => (
            <Badge
              key={`${install.kind}:${install.path}`}
              variant="outline"
              size="sm"
              title={install.path}
            >
              {installLabel(install)}
            </Badge>
          ))}
        </div>
        {linked && executableState !== "ok" ? (
          <div className="mt-2 flex flex-wrap items-center gap-1.5">
            <Badge variant="warning" size="sm">
              {executableState === "moved" ? (
                <T>Saved program not found here</T>
              ) : (
                <T>Not found on this machine</T>
              )}
            </Badge>
            {executableState === "moved" ? (
              <Button size="xs" variant="outline" disabled={!canManage} onClick={onUpdatePath}>
                {gt("Update path")}
              </Button>
            ) : (
              <Button
                size="xs"
                variant="outline"
                disabled={!canManage}
                onClick={() => setChoosing((open) => !open)}
              >
                {gt("Choose executable…")}
              </Button>
            )}
            <Button size="xs" variant="ghost-muted" disabled={!canManage} onClick={onDisable}>
              {gt("Disable")}
            </Button>
          </div>
        ) : null}
        {driver !== undefined && !configured && !canEnable ? (
          <p className="mt-1.5 text-2xs text-muted-foreground">
            <T>
              Only its settings folder was found; the program itself was not. Install it, or choose
              its executable.
            </T>
          </p>
        ) : null}
        {choosing ? (
          <form
            className="mt-2 flex items-center gap-1.5"
            onSubmit={(event) => {
              event.preventDefault();
              if (chosenPath.trim() === "") return;
              onChooseExecutable(chosenPath);
              setChoosing(false);
            }}
          >
            <Input
              size="sm"
              autoFocus
              aria-label={gt("Path to {harness}'s executable", { harness: harness.name })}
              placeholder={gt(
                "Full path, e.g. C:\\Users\\you\\AppData\\Roaming\\npm\\opencode.cmd",
              )}
              value={chosenPath}
              onChange={(event) => setChosenPath(event.currentTarget.value)}
            />
            <Button size="xs" type="submit" disabled={chosenPath.trim() === ""}>
              {gt("Save")}
            </Button>
          </form>
        ) : null}
      </div>
      <div className="flex shrink-0 items-center gap-1.5 pt-0.5">
        {driver !== undefined ? (
          configured ? (
            executableState === "ok" ? (
              <Badge variant="success" size="sm">
                <T>Enabled</T>
              </Badge>
            ) : null
          ) : !canEnable ? (
            <>
              <Button
                size="xs"
                variant="outline"
                disabled={!canManage}
                onClick={() => setChoosing((open) => !open)}
              >
                {gt("Choose executable…")}
              </Button>
              <Button size="xs" variant="ghost-muted" onClick={onHide}>
                {gt("Hide")}
              </Button>
            </>
          ) : (
            <Button
              size="xs"
              variant="outline"
              disabled={!canManage || enabling}
              aria-busy={enabling}
              onClick={() => onEnable(driver)}
            >
              {enabling ? <Spinner /> : null}
              {gt("Enable")}
            </Button>
          )
        ) : acp !== undefined ? (
          connectedAcp ? (
            executableState === "ok" ? (
              <Badge variant="success" size="sm">
                <T>Connected</T>
              </Badge>
            ) : null
          ) : (
            <Button
              size="xs"
              variant="outline"
              disabled={!canConnect || connecting}
              aria-busy={connecting}
              onClick={onConnect}
            >
              {connecting ? <Spinner /> : null}
              {gt("Connect ACP")}
            </Button>
          )
        ) : (
          <span className="text-xs text-muted-foreground">
            <T>No adapter yet</T>
          </span>
        )}
      </div>
    </div>
  );
}

/**
 * The harnesses a developer already has: CLIs on PATH, agents bundled inside VS Code-family
 * extensions, desktop apps, and config folders. Detection is read-only, so it never starts a tool.
 */
export function DetectedHarnessesSection({
  environmentId,
  canManage,
  acpAllowed,
  onSelectInstance,
}: {
  readonly environmentId: EnvironmentId;
  readonly canManage: boolean;
  readonly acpAllowed: boolean;
  readonly onSelectInstance?: (instanceId: ProviderInstanceId) => void;
}) {
  const gt = useGT();
  const registry = useContext(RegistryContext);
  const settings = useEnvironmentSettings(environmentId);
  const persistProviderInstance = usePersistEnvironmentProviderInstanceMutation(environmentId);
  const [scan, setScan] = useState<ScanState>({ status: "idle" });
  const [scanCount, setScanCount] = useState(0);
  const [enabling, setEnabling] = useState<ReadonlySet<string>>(() => new Set());
  const [connecting, setConnecting] = useState<string | null>(null);
  const [hidden, setHidden] = useState<ReadonlySet<string>>(() =>
    readHiddenHarnesses(typeof window === "undefined" ? undefined : window.localStorage),
  );
  const [showHidden, setShowHidden] = useState(false);
  const hideHarness = (harnessId: string) => {
    const next = new Set(hidden).add(harnessId);
    setHidden(next);
    writeHiddenHarnesses(typeof window === "undefined" ? undefined : window.localStorage, next);
  };
  const unhideHarness = (harnessId: string) => {
    const next = new Set(hidden);
    next.delete(harnessId);
    setHidden(next);
    writeHiddenHarnesses(typeof window === "undefined" ? undefined : window.localStorage, next);
  };

  /** Saves an instance from this section and reports a failure the same way enable does. */
  const saveInstance = async (
    harness: DiscoveredHarness,
    instanceId: ProviderInstanceId,
    instance: ProviderInstanceConfig,
  ) => {
    const result = await persistProviderInstance({ operation: "upsert", instanceId, instance });
    if (result._tag === "Success") return;
    const error = squashAtomCommandFailure(result);
    toastManager.add({
      type: "error",
      title: gt("Could not update {harness}", { harness: harness.name }),
      description:
        error instanceof Error ? error.message : gt("The provider settings update failed."),
    });
  };
  const requestedScan = useRef(false);
  const scannedEnvironmentId = useRef(environmentId);

  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- clears the scan when the selected machine changes, then rescans if the developer had asked for one
  useEffect(() => {
    const action = harnessScanOnEnvironmentChange({
      scannedEnvironmentId: scannedEnvironmentId.current,
      environmentId,
      requested: requestedScan.current,
    });
    if (action === "keep") return;
    scannedEnvironmentId.current = environmentId;
    setEnabling(new Set());
    setConnecting(null);
    setScan(action === "rescan" ? { status: "scanning" } : { status: "idle" });
  }, [environmentId]);

  // Scans only on request: probing every installed CLI on page open is heavy enough to starve the
  // connection's keep-alive on a busy machine.
  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- runs the scan the user asked for
  useEffect(() => {
    if (scanCount === 0) return;
    let active = true;
    void runAtomCommand(
      registry,
      serverEnvironment.discoverHarnesses,
      { environmentId, input: { fresh: scanCount > 0 } },
      { label: "discover harnesses", reportFailure: false, reportDefect: true },
    ).then((result) => {
      if (!active) return;
      if (result._tag === "Failure") {
        const error = squashAtomCommandFailure(result);
        setScan({
          status: "failed",
          message: error instanceof Error ? error.message : m(msg("The scan failed.")),
        });
        return;
      }
      setScan({ status: "done", result: result.value });
    });
    return () => {
      active = false;
    };
  }, [environmentId, registry, scanCount]);

  const enable = async (harness: DiscoveredHarness, driver: ProviderDriverKind) => {
    const instanceId = defaultInstanceIdForDriver(driver);
    // A binary found in an extension or desktop app is not on PATH, so pin it for the provider.
    const executable = harness.installs.find(
      (install) => install.kind === "cli" || install.kind === "desktop-app",
    );
    setEnabling((previous) => new Set(previous).add(driver));
    const result = await persistProviderInstance({
      operation: "upsert",
      instanceId,
      instance: enabledHarnessInstance({
        driver,
        existing: settings.providerInstances?.[instanceId],
        binaryPath: executable?.path,
      }),
    });
    setEnabling((previous) => {
      const next = new Set(previous);
      next.delete(driver);
      return next;
    });
    if (result._tag === "Success") {
      onSelectInstance?.(instanceId);
      return;
    }
    const error = squashAtomCommandFailure(result);
    toastManager.add({
      type: "error",
      title: gt("Could not enable {harness}", { harness: harness.name }),
      description:
        error instanceof Error ? error.message : gt("The provider settings update failed."),
    });
  };

  const connectAcp = async (harness: DiscoveredHarness) => {
    const acp = harness.acp;
    if (acp === undefined) return;
    const instanceId = ProviderInstanceId.make(harness.id);
    const existing = settings.providerInstances?.[instanceId];
    const config = (existing?.config ?? {}) as Record<string, unknown>;
    setConnecting(harness.id);
    const result = await persistProviderInstance({
      operation: "upsert",
      instanceId,
      instance: {
        ...existing,
        displayName: existing?.displayName ?? harness.name,
        driver: ACP_REGISTRY_DRIVER,
        enabled: true,
        config: {
          ...config,
          source: "local",
          agentId: "",
          commandPath: acp.command,
          commandArgs: [...acp.args],
        },
      },
    });
    setConnecting(null);
    if (result._tag === "Success") {
      onSelectInstance?.(instanceId);
      return;
    }
    const error = squashAtomCommandFailure(result);
    toastManager.add({
      type: "error",
      title: gt("Could not connect {harness}", { harness: harness.name }),
      description:
        error instanceof Error ? error.message : gt("The provider settings update failed."),
    });
  };

  const allHarnesses = scan.status === "done" ? scan.result.harnesses : [];
  const hiddenHarnesses = allHarnesses.filter((harness) => hidden.has(harness.id));
  const harnesses = showHidden
    ? allHarnesses
    : allHarnesses.filter((harness) => !hidden.has(harness.id));
  const rescanning = scan.status === "scanning";
  const startScan = () => {
    requestedScan.current = true;
    setScan({ status: "scanning" });
    setScanCount((count) => count + 1);
  };

  return (
    <SettingsSection
      title={gt("Detected on this machine")}
      headerAction={
        scan.status === "idle" ? undefined : (
          <Button
            size="xs"
            variant="ghost-muted"
            disabled={rescanning}
            aria-busy={rescanning}
            onClick={startScan}
          >
            <RefreshIcon refreshing={rescanning} />
            {scan.status === "done" || scan.status === "failed" ? gt("Rescan") : gt("Scan")}
          </Button>
        )
      }
    >
      {scan.status === "idle" ? (
        <div className="flex flex-col items-start gap-2.5 px-3 py-4 sm:px-4">
          <Button size="sm" onClick={startScan}>
            <RefreshIcon refreshing={false} />
            {gt("Scan")}
          </Button>
          <p className="text-sm text-muted-foreground">
            <T>
              Scan this machine for agent CLIs, VS Code extensions, and desktop apps installed
              outside Ortres.
            </T>
          </p>
        </div>
      ) : scan.status === "scanning" ? (
        <div className="flex items-center gap-2 px-3 py-4 text-sm text-muted-foreground sm:px-4">
          <Spinner />
          <T>Looking for agent harnesses…</T>
        </div>
      ) : scan.status === "failed" ? (
        <div className="px-3 py-4 text-sm text-muted-foreground sm:px-4">
          {gt("Could not scan this machine: {message}", { message: scan.message })}
        </div>
      ) : harnesses.length === 0 ? (
        <div className="px-3 py-4 text-sm text-muted-foreground sm:px-4">
          <T>
            No agent CLIs or VS Code extensions were found on this machine. Install one, then
            rescan.
          </T>
        </div>
      ) : (
        <SettingsGroup divided={false}>
          {harnesses.map((harness) => {
            const driver = harness.driver;
            const instance =
              driver === undefined
                ? undefined
                : settings.providerInstances?.[defaultInstanceIdForDriver(driver)];
            const configured = instance !== undefined && resolveProviderInstanceEnabled(instance);
            const canEnable = harness.installs.some(
              (install) => install.kind === "cli" || install.kind === "desktop-app",
            );
            const acpInstance =
              harness.acp === undefined
                ? undefined
                : settings.providerInstances?.[ProviderInstanceId.make(harness.id)];
            const connectedAcp =
              acpInstance !== undefined &&
              acpInstance.driver === ACP_REGISTRY_DRIVER &&
              resolveProviderInstanceEnabled(acpInstance);
            const programPaths = harness.installs
              .filter((install) => install.kind === "cli" || install.kind === "desktop-app")
              .map((install) => install.path);
            // Settings alone do not prove the program is here: check it against this scan.
            const linkedInstance = driver !== undefined ? instance : acpInstance;
            const executableState = harnessExecutableState({
              savedPath: savedExecutablePath(linkedInstance),
              scannedPaths:
                harness.acp === undefined ? programPaths : [harness.acp.command, ...programPaths],
            });
            const linkedInstanceId =
              driver !== undefined
                ? defaultInstanceIdForDriver(driver)
                : ProviderInstanceId.make(harness.id);
            return (
              <HarnessRow
                key={harness.id}
                harness={harness}
                configured={configured}
                canEnable={canEnable}
                connectedAcp={connectedAcp}
                canConnect={canManage && acpAllowed}
                canManage={canManage}
                enabling={driver !== undefined && enabling.has(driver)}
                connecting={connecting === harness.id}
                onEnable={(nextDriver) => void enable(harness, nextDriver)}
                onConnect={() => void connectAcp(harness)}
                executableState={executableState}
                onUpdatePath={() => {
                  if (driver === undefined) {
                    void connectAcp(harness);
                    return;
                  }
                  const [found] = programPaths;
                  if (found === undefined) return;
                  void saveInstance(
                    harness,
                    linkedInstanceId,
                    chosenExecutableInstance({ driver, existing: instance, binaryPath: found }),
                  );
                }}
                onDisable={() => {
                  if (linkedInstance === undefined) return;
                  void saveInstance(harness, linkedInstanceId, {
                    ...linkedInstance,
                    enabled: false,
                  });
                }}
                onChooseExecutable={(path) => {
                  if (driver !== undefined) {
                    void saveInstance(
                      harness,
                      linkedInstanceId,
                      chosenExecutableInstance({ driver, existing: instance, binaryPath: path }),
                    );
                    return;
                  }
                  if (acpInstance === undefined) return;
                  const config = (acpInstance.config ?? {}) as Record<string, unknown>;
                  void saveInstance(harness, linkedInstanceId, {
                    ...acpInstance,
                    enabled: true,
                    config: { ...config, commandPath: path.trim() },
                  });
                }}
                onHide={() =>
                  hidden.has(harness.id) ? unhideHarness(harness.id) : hideHarness(harness.id)
                }
              />
            );
          })}
          {hiddenHarnesses.length === 0 ? null : (
            <div className="border-t border-border/50 px-3 py-2 sm:px-4">
              <Button
                size="xs"
                variant="ghost-muted"
                onClick={() => setShowHidden((open) => !open)}
              >
                {showHidden
                  ? gt("Hide hidden harnesses")
                  : gt("Show hidden ({count})", { count: hiddenHarnesses.length })}
              </Button>
            </div>
          )}
          {scan.result.scannedRoots.length === 0 ? null : (
            <p className="border-t border-border/50 px-3 py-2 text-2xs text-muted-foreground sm:px-4">
              <T>
                Scanned PATH, npm, bun and scoop folders, VS Code-family extension folders, desktop
                apps, and config folders.
              </T>
            </p>
          )}
        </SettingsGroup>
      )}
    </SettingsSection>
  );
}

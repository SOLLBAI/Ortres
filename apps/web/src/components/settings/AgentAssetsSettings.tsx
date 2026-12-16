import type {
  AgentAssetMcpServer,
  AgentAssetSkill,
  AgentAssetsResult,
  EnvironmentId,
  MarketplaceItem,
} from "@ortres/contracts";
import { RegistryContext, useAtomValue } from "@effect/atom-react";
import { runAtomCommand, squashAtomCommandFailure } from "@ortres/client-runtime/state/runtime";
import { useContext, useEffect, useState, type ReactNode } from "react";
import { msg, T, useGT } from "gt-react";
import { FolderPlusIcon, PuzzleIcon, RefreshCwIcon, ServerIcon, Trash2Icon } from "lucide-react";

import { m } from "../../i18n/messages";
import { serverEnvironment } from "../../state/server";
import { useProjects } from "../../state/entities";
import { Badge } from "../ui/badge";
import { Button } from "../ui/button";
import { Spinner } from "../ui/spinner";
import { Switch } from "../ui/switch";
import { toastManager } from "../ui/toast";
import { SettingsPageContainer, SettingsSection } from "./settingsLayout";
import { useSettingsScope } from "./SettingsScopeContext";
import {
  MARKETPLACE_UPDATED_EVENT,
  notifyMarketplaceUpdated,
  skillUpdateItem,
} from "../marketplace/marketplace.logic";
import { useMarketplaceCatalog } from "../marketplace/useMarketplaceCatalog";

const RESTART_REQUIRED_MESSAGE = msg(
  "Restart this environment to load Skills & MCP from its disk.",
);

type ScanState =
  | { readonly status: "scanning" }
  | { readonly status: "done"; readonly result: AgentAssetsResult }
  | { readonly status: "failed"; readonly message: string };

function AssetIcon({ children }: { children: ReactNode }) {
  return (
    <span className="mt-0.5 grid size-7 shrink-0 place-items-center rounded-md bg-muted/60 text-muted-foreground">
      {children}
    </span>
  );
}

function AssetPath({ children }: { children: string }) {
  return <p className="truncate font-mono text-2xs text-muted-foreground/60">{children}</p>;
}

/** The app library is shared across harnesses; project assets only apply inside that project. */
function OriginBadge({ origin, source }: { origin: string | undefined; source: string }) {
  return origin === "project" || origin === "harness" ? (
    <Badge variant="outline">{source}</Badge>
  ) : (
    <Badge variant="secondary">
      <T>Shared · app library</T>
    </Badge>
  );
}

function SkillRow({
  skill,
  action,
  busy,
  canChange,
  canUpdate,
  onUpdate,
  onRemove,
}: {
  skill: AgentAssetSkill;
  action?: ReactNode;
  busy: boolean;
  canChange: boolean;
  canUpdate: boolean;
  onUpdate: (skill: AgentAssetSkill) => void;
  onRemove: (skill: AgentAssetSkill) => void;
}) {
  const isLibrary = skill.origin !== "project" && skill.origin !== "harness";
  return (
    <div className="flex items-start gap-3 px-3 py-2.5 sm:px-4">
      <AssetIcon>
        <PuzzleIcon aria-hidden className="size-3.5" />
      </AssetIcon>
      <div className="min-w-0 flex-1 space-y-0.5">
        <div className="flex flex-wrap items-baseline gap-x-2">
          <span className="truncate text-sm font-medium text-foreground">{skill.name}</span>
          {skill.slug === skill.name ? null : (
            <span className="font-mono text-2xs text-muted-foreground/70">{skill.slug}</span>
          )}
          <OriginBadge origin={skill.origin} source={skill.source} />
        </div>
        {skill.description === null ? null : (
          <p className="line-clamp-2 text-xs text-muted-foreground">{skill.description}</p>
        )}
        <AssetPath>{skill.directory}</AssetPath>
      </div>
      {action === undefined ? null : <div className="shrink-0">{action}</div>}
      {isLibrary && canChange ? (
        <div className="flex shrink-0 items-center gap-1">
          {busy ? <Spinner className="size-3.5" /> : null}
          {canUpdate ? (
            <Button size="xs" variant="outline" disabled={busy} onClick={() => onUpdate(skill)}>
              <RefreshCwIcon className="mx-1 size-3" />
              <T>Update</T>
            </Button>
          ) : null}
          <Button
            size="xs"
            variant="ghost-destructive"
            disabled={busy}
            onClick={() => onRemove(skill)}
          >
            <Trash2Icon className="mx-1 size-3" />
            <T>Remove</T>
          </Button>
        </div>
      ) : null}
    </div>
  );
}

function McpRow({
  server,
  busy,
  canChange,
  onToggleEnabled,
  onRemove,
}: {
  server: AgentAssetMcpServer;
  busy: boolean;
  canChange: boolean;
  onToggleEnabled: (server: AgentAssetMcpServer, enabled: boolean) => void;
  onRemove: (server: AgentAssetMcpServer) => void;
}) {
  const gt = useGT();
  const detail = server.url ?? server.command ?? server.transport;
  const isLibrary = server.origin !== "project";
  return (
    <div className="flex items-start gap-3 px-3 py-2.5 sm:px-4">
      <AssetIcon>
        <ServerIcon aria-hidden className="size-3.5" />
      </AssetIcon>
      <div className="min-w-0 flex-1 space-y-0.5">
        <div className="flex flex-wrap items-center gap-x-2">
          <span className="truncate text-sm font-medium text-foreground">{server.name}</span>
          <OriginBadge origin={server.origin} source={server.source} />
          {server.disabled ? (
            <Badge variant="outline">
              <T>Disabled</T>
            </Badge>
          ) : null}
        </div>
        {detail === null ? null : (
          <p className="truncate text-xs text-muted-foreground">{detail}</p>
        )}
        <AssetPath>{server.path}</AssetPath>
      </div>
      {isLibrary && canChange ? (
        <div className="flex shrink-0 items-center gap-1">
          {busy ? <Spinner className="size-3.5" /> : null}
          <Switch
            checked={!server.disabled}
            disabled={busy}
            aria-label={
              server.disabled
                ? gt("Enable {name}", { name: server.name })
                : gt("Disable {name}", { name: server.name })
            }
            onCheckedChange={(checked) => onToggleEnabled(server, checked)}
          />
          <Button
            size="xs"
            variant="ghost-destructive"
            disabled={busy}
            onClick={() => onRemove(server)}
          >
            <Trash2Icon className="mx-1 size-3" />
            <T>Remove</T>
          </Button>
        </div>
      ) : null}
    </div>
  );
}

function ScanningRow({ label }: { label: string }) {
  return (
    <div className="flex items-center justify-center gap-2 px-3 py-6 text-xs text-muted-foreground">
      <Spinner className="size-3.5" />
      <span>{label}</span>
    </div>
  );
}

function EmptyLibrary({
  icon,
  title,
  hint,
  path,
}: {
  icon: ReactNode;
  title: string;
  hint: string;
  path: string;
}) {
  return (
    <div className="flex flex-col items-center gap-1.5 px-4 py-8 text-center">
      <span className="grid size-9 place-items-center rounded-full bg-muted/60 text-muted-foreground">
        {icon}
      </span>
      <p className="mt-1 text-sm font-medium text-foreground">{title}</p>
      <p className="max-w-sm text-xs text-muted-foreground">{hint}</p>
      <code className="mt-1 max-w-full truncate rounded-md bg-muted/50 px-2 py-1 font-mono text-2xs text-muted-foreground/80">
        {path}
      </code>
    </div>
  );
}

export function AgentAssetsSettingsPanel() {
  const { environment } = useSettingsScope();
  return (
    <SettingsPageContainer>
      <AgentAssetsLibrary environmentId={environment?.environmentId ?? null} />
    </SettingsPageContainer>
  );
}

/**
 * Every skill and MCP server the app knows about: the shared library (MCP servers injected
 * into every supported harness session, skills linked into Claude Code) plus each project's own
 * `.claude/skills` and `.mcp.json`.
 * Used by Settings and by Marketplace > Installed.
 */
export function AgentAssetsLibrary({ environmentId }: { environmentId: EnvironmentId | null }) {
  const gt = useGT();
  const registry = useContext(RegistryContext);
  const projects = useProjects();
  // A stable key so the scan re-runs only when the set of project folders changes.
  const projectRootsKey = JSON.stringify(
    projects
      .filter((project) => project.environmentId === environmentId && project.isScratch !== true)
      .map((project) => ({ path: project.workspaceRoot, title: project.title })),
  );
  const [scan, setScan] = useState<ScanState>({ status: "scanning" });
  const [importingDirectory, setImportingDirectory] = useState<string | null>(null);
  const projectRoots = JSON.parse(projectRootsKey) as Array<{ path: string; title: string }>;
  const canInstall = useAtomValue(
    serverEnvironment.installAgentSkill.permissionAtom(environmentId),
  );
  const [busySkill, setBusySkill] = useState<string | null>(null);
  const [busyMcpServer, setBusyMcpServer] = useState<string | null>(null);
  const marketplace = useMarketplaceCatalog(environmentId);

  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- the scan reads the app library from the environment disk
  useEffect(() => {
    if (environmentId === null) return;
    const projectRoots = JSON.parse(projectRootsKey) as Array<{ path: string; title: string }>;
    let active = true;
    const scanLibrary = () => {
      setScan({ status: "scanning" });
      void runAtomCommand(
        registry,
        serverEnvironment.listAgentAssets,
        { environmentId, input: { projectRoots } },
        { label: "list agent assets", reportFailure: false, reportDefect: true },
      ).then((result) => {
        if (!active) return;
        if (result._tag === "Failure") {
          const error = squashAtomCommandFailure(result);
          const message = error instanceof Error ? error.message : "";
          setScan({
            status: "failed",
            message: message.includes("Unknown request tag")
              ? m(RESTART_REQUIRED_MESSAGE)
              : message || m(msg("The scan failed.")),
          });
          return;
        }
        setScan({ status: "done", result: result.value });
      });
    };

    scanLibrary();
    window.addEventListener(MARKETPLACE_UPDATED_EVENT, scanLibrary);
    return () => {
      active = false;
      window.removeEventListener(MARKETPLACE_UPDATED_EVENT, scanLibrary);
    };
  }, [environmentId, registry, projectRootsKey]);

  const result = scan.status === "done" ? scan.result : null;
  const scanning = scan.status === "scanning" && environmentId !== null;
  // A project skill already copied into the library cannot be imported again without replacing it.
  const librarySkillKeys = new Set(
    (result?.skills ?? [])
      .filter((skill) => skill.origin !== "project" && skill.origin !== "harness")
      .flatMap((skill) => [skill.slug.toLowerCase(), skill.name.toLowerCase()]),
  );
  const alreadyInLibrary = (skill: AgentAssetSkill) =>
    librarySkillKeys.has(skill.slug.toLowerCase()) ||
    librarySkillKeys.has(skill.name.toLowerCase());

  const importSkill = async (directory: string) => {
    if (environmentId === null || importingDirectory !== null) return;
    setImportingDirectory(directory);
    const response = await runAtomCommand(
      registry,
      serverEnvironment.installAgentSkill,
      { environmentId, input: { directory, projectRoots } },
      { label: "install agent skill", reportFailure: false, reportDefect: true },
    );
    setImportingDirectory(null);
    if (response._tag === "Success") {
      setScan({ status: "done", result: response.value });
      return;
    }
    const error = squashAtomCommandFailure(response);
    toastManager.add({
      type: "error",
      title: gt("Could not import skill"),
      description: error instanceof Error ? error.message : gt("The import failed."),
    });
  };

  const updateSkill = async (skill: AgentAssetSkill, item: MarketplaceItem) => {
    if (environmentId === null) return;
    setBusySkill(skill.directory);
    const response = await runAtomCommand(
      registry,
      serverEnvironment.updateMarketplaceItem,
      { environmentId, input: { itemId: item.id } },
      { label: "update marketplace item", reportFailure: false, reportDefect: true },
    );
    setBusySkill(null);
    if (response._tag === "Success") {
      notifyMarketplaceUpdated();
      toastManager.add({
        type: "success",
        title: gt("Updated {name}", { name: skill.name }),
      });
      return;
    }
    const error = squashAtomCommandFailure(response);
    const message = error instanceof Error ? error.message : "";
    toastManager.add({
      type: "error",
      title: gt("Could not update skill"),
      description: message.includes("Unknown request tag")
        ? m(RESTART_REQUIRED_MESSAGE)
        : message || gt("The update failed."),
    });
  };

  const removeSkill = async (skill: AgentAssetSkill) => {
    if (environmentId === null) return;
    setBusySkill(skill.directory);
    const response = await runAtomCommand(
      registry,
      serverEnvironment.removeAgentSkill,
      { environmentId, input: { slug: skill.slug, projectRoots } },
      { label: "remove agent skill", reportFailure: false, reportDefect: true },
    );
    setBusySkill(null);
    if (response._tag === "Success") {
      setScan({ status: "done", result: response.value });
      toastManager.add({
        type: "success",
        title: gt("Removed {name}", { name: skill.name }),
      });
      return;
    }
    const error = squashAtomCommandFailure(response);
    const message = error instanceof Error ? error.message : "";
    toastManager.add({
      type: "error",
      title: gt("Could not remove skill"),
      description: message.includes("Unknown request tag")
        ? m(RESTART_REQUIRED_MESSAGE)
        : message || gt("The removal failed."),
    });
  };

  const removeMcpServer = async (server: AgentAssetMcpServer) => {
    if (environmentId === null) return;
    setBusyMcpServer(server.name);
    const response = await runAtomCommand(
      registry,
      serverEnvironment.removeAgentMcpServer,
      { environmentId, input: { name: server.name, projectRoots } },
      { label: "remove agent MCP server", reportFailure: false, reportDefect: true },
    );
    setBusyMcpServer(null);
    if (response._tag === "Success") {
      setScan({ status: "done", result: response.value });
      toastManager.add({
        type: "success",
        title: gt("Removed {name}", { name: server.name }),
      });
      return;
    }
    const error = squashAtomCommandFailure(response);
    const message = error instanceof Error ? error.message : "";
    toastManager.add({
      type: "error",
      title: gt("Could not remove MCP server"),
      description: message.includes("Unknown request tag")
        ? m(RESTART_REQUIRED_MESSAGE)
        : message || gt("The removal failed."),
    });
  };

  const setMcpServerEnabled = async (server: AgentAssetMcpServer, enabled: boolean) => {
    if (environmentId === null) return;
    setBusyMcpServer(server.name);
    const response = await runAtomCommand(
      registry,
      serverEnvironment.setAgentMcpServerEnabled,
      { environmentId, input: { name: server.name, enabled, projectRoots } },
      { label: "set agent MCP server enabled", reportFailure: false, reportDefect: true },
    );
    setBusyMcpServer(null);
    if (response._tag === "Success") {
      setScan({ status: "done", result: response.value });
      return;
    }
    const error = squashAtomCommandFailure(response);
    const message = error instanceof Error ? error.message : "";
    toastManager.add({
      type: "error",
      title: gt("Could not update MCP server"),
      description: message.includes("Unknown request tag")
        ? m(RESTART_REQUIRED_MESSAGE)
        : message || gt("The update failed."),
    });
  };

  return (
    <>
      <SettingsSection id="skills" title={gt("Skills")} collapsible>
        {scanning ? (
          <ScanningRow label={gt("Loading skills…")} />
        ) : result === null ? null : result.skills.length === 0 ? (
          <EmptyLibrary
            icon={<PuzzleIcon aria-hidden className="size-4" />}
            title={gt("No skills installed")}
            hint={gt("Skills you import live in the app library and are linked into Claude Code.")}
            path={result.libraryPath}
          />
        ) : (
          result.skills.map((skill) => {
            const updateItem = skillUpdateItem(marketplace.items, skill);
            return (
              <SkillRow
                key={`${skill.directory}:${skill.slug}`}
                skill={skill}
                busy={busySkill === skill.directory}
                canChange={canInstall}
                canUpdate={updateItem !== null}
                onUpdate={(selected) => {
                  if (updateItem !== null) void updateSkill(selected, updateItem);
                }}
                onRemove={(selected) => void removeSkill(selected)}
                action={
                  canInstall &&
                  (skill.origin === "project" || skill.origin === "harness") &&
                  !alreadyInLibrary(skill) ? (
                    <Button
                      size="xs"
                      variant="outline"
                      disabled={importingDirectory !== null}
                      onClick={() => void importSkill(skill.directory)}
                    >
                      {importingDirectory === skill.directory ? (
                        <Spinner className="mx-1 size-3.5" />
                      ) : (
                        <FolderPlusIcon className="mx-1 size-3.5" />
                      )}
                      <T>Add to library</T>
                    </Button>
                  ) : undefined
                }
              />
            );
          })
        )}
      </SettingsSection>

      <SettingsSection id="mcp" title={gt("MCP servers")} collapsible>
        {scanning ? (
          <ScanningRow label={gt("Loading MCP servers…")} />
        ) : result === null ? null : result.mcpServers.length === 0 ? (
          <EmptyLibrary
            icon={<ServerIcon aria-hidden className="size-4" />}
            title={gt("No MCP servers installed")}
            hint={gt(
              "Install MCP servers from the Marketplace or add them to mcp.json in the app library; they reach Claude Code, Codex, Cursor, OpenCode, Muse, and ACP agents.",
            )}
            path={result.libraryPath}
          />
        ) : (
          result.mcpServers.map((server) => (
            <McpRow
              key={`${server.path}:${server.name}`}
              server={server}
              busy={busyMcpServer === server.name}
              canChange={canInstall}
              onToggleEnabled={(selected, enabled) => void setMcpServerEnabled(selected, enabled)}
              onRemove={(selected) => void removeMcpServer(selected)}
            />
          ))
        )}
      </SettingsSection>

      {scan.status === "failed" ? (
        <p className="rounded-lg border border-destructive/30 bg-destructive/5 px-3 py-2 text-xs text-destructive">
          {scan.message}
        </p>
      ) : null}
      {environmentId === null ? (
        <p className="text-xs text-muted-foreground">
          <T>Choose an environment to load its app library.</T>
        </p>
      ) : null}
    </>
  );
}

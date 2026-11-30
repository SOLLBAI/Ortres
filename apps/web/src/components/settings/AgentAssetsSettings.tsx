import type { AgentAssetMcpServer, AgentAssetSkill, AgentAssetsResult } from "@t3tools/contracts";
import { RegistryContext } from "@effect/atom-react";
import { runAtomCommand, squashAtomCommandFailure } from "@t3tools/client-runtime/state/runtime";
import { useContext, useEffect, useState, type ReactNode } from "react";
import { msg, T, useGT } from "gt-react";
import { FolderPlusIcon, PuzzleIcon, ServerIcon } from "lucide-react";

import { m } from "../../i18n/messages";
import { readLocalApi } from "../../localApi";
import { serverEnvironment } from "../../state/server";
import { Badge } from "../ui/badge";
import { Button } from "../ui/button";
import { Spinner } from "../ui/spinner";
import { toastManager } from "../ui/toast";
import { SettingsPageContainer, SettingsSection } from "./settingsLayout";
import { useSettingsScope } from "./SettingsScopeContext";
import { MARKETPLACE_UPDATED_EVENT } from "../marketplace/marketplace.logic";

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

function SkillRow({ skill }: { skill: AgentAssetSkill }) {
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
        </div>
        {skill.description === null ? null : (
          <p className="line-clamp-2 text-xs text-muted-foreground">{skill.description}</p>
        )}
        <AssetPath>{skill.directory}</AssetPath>
      </div>
    </div>
  );
}

function McpRow({ server }: { server: AgentAssetMcpServer }) {
  const detail = server.url ?? server.command ?? server.transport;
  return (
    <div className="flex items-start gap-3 px-3 py-2.5 sm:px-4">
      <AssetIcon>
        <ServerIcon aria-hidden className="size-3.5" />
      </AssetIcon>
      <div className="min-w-0 flex-1 space-y-0.5">
        <div className="flex flex-wrap items-center gap-x-2">
          <span className="truncate text-sm font-medium text-foreground">{server.name}</span>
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
  const gt = useGT();
  const registry = useContext(RegistryContext);
  const { environment } = useSettingsScope();
  const environmentId = environment?.environmentId ?? null;
  const [scan, setScan] = useState<ScanState>({ status: "scanning" });
  const [importing, setImporting] = useState(false);
  const api = readLocalApi();
  const canImport = api !== undefined;

  // oxlint-disable-next-line t3code/no-unreasoned-state-sync -- the scan reads the app library from the environment disk
  useEffect(() => {
    if (environmentId === null) return;
    let active = true;
    const scanLibrary = () => {
      setScan({ status: "scanning" });
      void runAtomCommand(
        registry,
        serverEnvironment.listAgentAssets,
        { environmentId, input: {} },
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
  }, [environmentId, registry]);

  const result = scan.status === "done" ? scan.result : null;
  const scanning = scan.status === "scanning" && environmentId !== null;

  const importSkill = async () => {
    if (environmentId === null || api === undefined) return;
    const directory = await api.dialogs.pickFolder({ targetEnvironmentId: environmentId });
    if (directory === null) return;
    setImporting(true);
    const response = await runAtomCommand(
      registry,
      serverEnvironment.installAgentSkill,
      { environmentId, input: { directory } },
      { label: "install agent skill", reportFailure: false, reportDefect: true },
    );
    setImporting(false);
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

  return (
    <SettingsPageContainer>
      <SettingsSection
        id="skills"
        title={gt("Skills")}
        headerAction={
          canImport ? (
            <Button
              size="xs"
              variant="outline"
              disabled={environmentId === null || importing}
              onClick={() => void importSkill()}
            >
              {importing ? (
                <Spinner className="mx-1 size-3.5" />
              ) : (
                <FolderPlusIcon className="mx-1 size-3.5" />
              )}
              <T>Import skill</T>
            </Button>
          ) : null
        }
      >
        {scanning ? (
          <ScanningRow label={gt("Loading skills…")} />
        ) : result === null ? null : result.skills.length === 0 ? (
          <EmptyLibrary
            icon={<PuzzleIcon aria-hidden className="size-4" />}
            title={gt("No skills installed")}
            hint={gt(
              "Skills you import live in the app library and are available to every thread.",
            )}
            path={result.libraryPath}
          />
        ) : (
          result.skills.map((skill) => (
            <SkillRow key={`${skill.directory}:${skill.slug}`} skill={skill} />
          ))
        )}
      </SettingsSection>

      <SettingsSection id="mcp" title={gt("MCP servers")}>
        {scanning ? (
          <ScanningRow label={gt("Loading MCP servers…")} />
        ) : result === null ? null : result.mcpServers.length === 0 ? (
          <EmptyLibrary
            icon={<ServerIcon aria-hidden className="size-4" />}
            title={gt("No MCP servers installed")}
            hint={gt("Add server entries to mcp.json in the app library; they appear here.")}
            path={result.libraryPath}
          />
        ) : (
          result.mcpServers.map((server) => (
            <McpRow key={`${server.path}:${server.name}`} server={server} />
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
    </SettingsPageContainer>
  );
}

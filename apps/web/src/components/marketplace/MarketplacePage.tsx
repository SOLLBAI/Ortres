import { runAtomCommand, squashAtomCommandFailure } from "@ortres/client-runtime/state/runtime";
import {
  effectiveMarketplaceScope,
  type EnvironmentId,
  marketplaceScopeEnforced,
  type MarketplaceCredentialField,
  type MarketplaceInstallScope,
  type MarketplaceItem,
  type MarketplaceSnapshot,
} from "@ortres/contracts";
import { RegistryContext, useAtomValue } from "@effect/atom-react";
import { useGT, useMessages } from "gt-react";
import { msg } from "gt-react";
import {
  CheckIcon,
  ExternalLinkIcon,
  PlugZapIcon,
  RefreshCcwIcon,
  Settings2Icon,
  ShieldCheckIcon,
  StoreIcon,
  XIcon,
} from "lucide-react";
/* oxlint-disable react/exhaustive-effect-dependencies, react/set-state-in-effect, t3code/no-unreasoned-state-sync -- loads marketplace data on environment change */
import { useContext, useEffect, useState } from "react";
import { requestConfirmDialog } from "~/confirmDialog";
import { toastManager } from "~/components/ui/toast";
import { Button } from "~/components/ui/button";
import { Badge } from "~/components/ui/badge";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "~/components/ui/dialog";
import {
  Empty,
  EmptyContent,
  EmptyDescription,
  EmptyHeader,
  EmptyMedia,
  EmptyTitle,
} from "~/components/ui/empty";
import { Input } from "~/components/ui/input";
import { ScrollArea } from "~/components/ui/scroll-area";
import {
  Select,
  SelectItem,
  SelectPopup,
  SelectTrigger,
  SelectValue,
} from "~/components/ui/select";
import { Switch } from "~/components/ui/switch";
import { SidebarInset } from "~/components/ui/sidebar";
import { WorkspacePageContainer } from "~/components/WorkspacePageContainer";
import { serverEnvironment } from "~/state/server";
import { useEnvironmentQuery } from "~/state/query";
import { useAtomCommand } from "~/state/use-atom-command";
import { useEnvironments } from "~/state/environments";
import { useProjects } from "~/state/entities";
import { useLocalStorage } from "~/hooks/useLocalStorage";
import { lastUsedProjectKeySchema } from "~/hooks/useHandleNewThread";
import {
  AGENTS_WORKSPACE_PROJECT_STORAGE_KEY,
  resolveAgentsWorkspaceProject,
} from "~/components/agentsWorkspace/agentsProjectSelection";
import { AgentAssetsLibrary } from "../settings/AgentAssetsSettings";
import { usePrimaryEnvironmentId, useEnvironmentProviders } from "~/state/environments";
import { cn } from "~/lib/utils";
import { useFormattingLocale } from "~/i18n/I18nProvider";

import {
  MARKETPLACE_CATEGORY_DESCRIPTIONS,
  MARKETPLACE_CATEGORY_LABELS,
  MARKETPLACE_SECTION_LABELS,
  agentTemplateDependencies,
  allTags,
  missingAgentTemplateDependencies,
  canSubmitInstall,
  categoryOf,
  createInstallDialog,
  dependencyInstallToast,
  filterMarketplaceItems,
  finishInstallDialog,
  hasValidScopeSelection,
  installedItems,
  installedScopeLabel,
  missingRequiredCredentials,
  marketplaceAgentOptions,
  marketplaceEnvironmentItems,
  marketplaceProjectOptions,
  marketplaceScopeApplies,
  notifyMarketplaceUpdated,
  resolveMarketplaceEnvironmentId,
  searchSuggestions,
  setInstallDialogBusy,
  statusLabel,
  toggleClearedCredentialKey,
  updateItems,
  withItemBusy,
  type MarketplaceInstallDialogState,
} from "./marketplace.logic";
import { MarketplaceItemCard, MarketplaceItemIcon } from "./MarketplaceItemCard";
import { installLabel, statusVariant } from "./presentation";

type MarketplaceSection = keyof typeof MARKETPLACE_SECTION_LABELS;

const SECTIONS: MarketplaceSection[] = [
  "discover",
  "integration",
  "mcp",
  "skill",
  "agent-template",
  "installed",
  "updates",
];

export function MarketplacePage() {
  const gt = useGT();
  const m = useMessages();
  const locale = useFormattingLocale();
  const registry = useContext(RegistryContext);
  const { environments } = useEnvironments();
  const projects = useProjects();
  const providersByEnvironment = useEnvironmentProviders();
  const primaryEnvironmentId = usePrimaryEnvironmentId();
  // Default to the project the Agents page reads, so an install lands where its catalog looks.
  const [agentsProjectKey] = useLocalStorage(
    AGENTS_WORKSPACE_PROJECT_STORAGE_KEY,
    null,
    lastUsedProjectKeySchema,
  );
  const activeProject = resolveAgentsWorkspaceProject(projects, agentsProjectKey);
  const [chosenEnvironmentId, setChosenEnvironmentId] = useState<EnvironmentId | null>(null);
  const environmentId = resolveMarketplaceEnvironmentId({
    machines: environments,
    chosenEnvironmentId,
    projectEnvironmentId: activeProject?.environmentId ?? null,
    primaryEnvironmentId,
  });
  const environmentItems = marketplaceEnvironmentItems(
    environments.map((environment) => ({
      environmentId: environment.environmentId,
      label: environment.label,
      isPrimary: environment.entry.target._tag === "PrimaryConnectionTarget",
    })),
  );
  const environmentLabel =
    environmentItems.find((item) => item.value === environmentId)?.label ?? null;
  const canOperate = useAtomValue(
    serverEnvironment.installMarketplaceItem.permissionAtom(environmentId),
  );

  const installCommand = useAtomCommand(serverEnvironment.installMarketplaceItem, {
    reportFailure: false,
  });
  const configureCommand = useAtomCommand(serverEnvironment.configureMarketplaceItem, {
    reportFailure: false,
  });
  const assignCommand = useAtomCommand(serverEnvironment.assignMarketplaceItem, {
    reportFailure: false,
  });
  const setEnabledCommand = useAtomCommand(serverEnvironment.setMarketplaceEnabled, {
    reportFailure: false,
  });
  const setToolCommand = useAtomCommand(serverEnvironment.setMarketplaceTool, {
    reportFailure: false,
  });
  const testCommand = useAtomCommand(serverEnvironment.testMarketplaceItem, {
    reportFailure: false,
  });
  const updateCommand = useAtomCommand(serverEnvironment.updateMarketplaceItem, {
    reportFailure: false,
  });
  const uninstallCommand = useAtomCommand(serverEnvironment.uninstallMarketplaceItem, {
    reportFailure: false,
  });

  const [snapshot, setSnapshot] = useState<MarketplaceSnapshot | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [section, setSection] = useState<MarketplaceSection>("discover");
  const [query, setQuery] = useState("");
  const [sort, setSort] = useState<"recommended" | "recent" | "name" | "publisher">("recommended");
  const [tag, setTag] = useState<string | null>(null);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [busyItemIds, setBusyItemIds] = useState<ReadonlySet<string>>(() => new Set());
  const [installDialog, setInstallDialog] = useState<MarketplaceInstallDialogState | null>(null);

  // The snapshot and any open dialog belong to the previous machine, so switching starts clean.
  const chooseEnvironment = (next: EnvironmentId) => {
    if (next === environmentId) return;
    setChosenEnvironmentId(next);
    setInstallDialog(null);
    setSelectedId(null);
    setSnapshot(null);
    setError(null);
    setLoading(true);
  };

  const setItemBusy = (itemId: string, busy: boolean) => {
    setBusyItemIds((current) => withItemBusy(current, itemId, busy));
  };

  const load = async () => {
    if (environmentId === null) {
      setLoading(false);
      setSnapshot(null);
      return;
    }
    setLoading(true);
    const result = await runAtomCommand(
      registry,
      serverEnvironment.listMarketplace,
      {
        environmentId,
        input: {},
      },
      { label: "marketplace:list", reportFailure: false, reportDefect: true },
    );
    if (result._tag === "Success") {
      setSnapshot(result.value as MarketplaceSnapshot);
      setError(null);
    } else {
      setError(
        squashAtomCommandFailure(result) instanceof Error
          ? (squashAtomCommandFailure(result) as Error).message
          : m(msg("Could not load the marketplace.")),
      );
    }
    setLoading(false);
  };

  useEffect(() => {
    void load();
  }, [environmentId]);

  // The server pushes a new snapshot whenever the marketplace changes elsewhere (CLI or another
  // client), so this page follows it without a manual reload.
  const liveSnapshot = useEnvironmentQuery(
    environmentId === null ? null : serverEnvironment.marketplaceLive({ environmentId, input: {} }),
  );
  useEffect(() => {
    if (liveSnapshot.data !== null) setSnapshot(liveSnapshot.data);
  }, [liveSnapshot.data]);

  const items = snapshot?.items ?? [];
  const category = categoryOf(section);
  const filtered = filterMarketplaceItems(items, {
    category: section === "discover" ? null : category,
    query,
    tag: section === "installed" ? null : tag,
    sort: section === "installed" ? "recommended" : sort,
    installedOnly: section === "installed",
    updatesOnly: section === "updates",
  });
  const selectedItem =
    selectedId === null ? null : (items.find((item) => item.id === selectedId) ?? null);
  const suggestions = searchSuggestions(items, query);
  const tags = allTags(items);
  const sectionCount = (value: MarketplaceSection): number | null =>
    value === "installed"
      ? installedItems(items).length
      : value === "updates"
        ? updateItems(items).length
        : null;
  const projectOptions = marketplaceProjectOptions(projects, environmentId);
  const agentOptions = marketplaceAgentOptions(providersByEnvironment, environmentId);

  const installTarget = installDialog?.item ?? null;

  const credentialFields: ReadonlyArray<MarketplaceCredentialField> =
    installTarget === null
      ? []
      : installTarget.category === "integration" && installTarget.integration !== null
        ? installTarget.integration.credentials
        : installTarget.category === "mcp" && installTarget.mcp !== null
          ? installTarget.mcp.requiredEnv
          : [];

  const canSubmit = canSubmitInstall(installDialog, canOperate, credentialFields);

  const openInstall = (item: MarketplaceItem) => {
    setInstallDialog(createInstallDialog(item));
  };

  const updateInstallDialog = (patch: Partial<MarketplaceInstallDialogState>) => {
    setInstallDialog((current) => (current === null ? current : { ...current, ...patch }));
  };

  const reportActionFailure = (cause: unknown) => {
    toastManager.add({
      type: "error",
      title: gt("Marketplace action failed"),
      description: cause instanceof Error ? cause.message : gt("The operation did not complete."),
    });
  };
  const reportInstallFailure = (itemId: string, cause: unknown) => {
    reportActionFailure(cause);
    const message = cause instanceof Error ? cause.message : gt("The operation did not complete.");
    setInstallDialog((current) => setInstallDialogBusy(current, itemId, false, message));
  };

  const submitInstall = async () => {
    if (environmentId === null || installDialog === null || !canOperate) return;
    const item = installDialog.item;
    const itemId = item.id;
    const fields = credentialFields;
    const missing = missingRequiredCredentials(fields, installDialog.credentials);
    if (missing.length > 0) {
      setInstallDialog((current) =>
        setInstallDialogBusy(current, itemId, false, gt("Fill in the required credentials.")),
      );
      return;
    }
    const scope = effectiveMarketplaceScope(item.category, installDialog.scope);
    if (!hasValidScopeSelection(scope, installDialog.projectIds, installDialog.agentIds)) {
      setInstallDialog((current) =>
        setInstallDialogBusy(current, itemId, false, gt("Select at least one {scope}.", { scope })),
      );
      return;
    }
    setInstallDialog((current) => setInstallDialogBusy(current, itemId, true));
    const credentialEntries = Object.entries(installDialog.credentials)
      .filter(([, value]) => value.trim() !== "")
      .map(([key, value]) => ({ key, value: value.trim() }));
    const clearedEntries = [...installDialog.clearedCredentialKeys].map((key) => ({
      key,
      value: "",
    }));
    const installed = item.installation !== null;
    const input = {
      itemId,
      scope,
      projectIds: scope === "project" ? installDialog.projectIds : [],
      agentIds: scope === "agent" ? installDialog.agentIds : [],
      configuration: [],
      credentials: credentialEntries,
    };

    try {
      if (installed) {
        if (credentialEntries.length > 0 || clearedEntries.length > 0) {
          const configured = await configureCommand({
            environmentId,
            input: {
              itemId,
              configuration: [],
              credentials: [...credentialEntries, ...clearedEntries],
            },
          });
          if (configured._tag !== "Success") {
            reportInstallFailure(itemId, squashAtomCommandFailure(configured));
            return;
          }
          setSnapshot(configured.value as MarketplaceSnapshot);
          notifyMarketplaceUpdated();
        }
        const result = await assignCommand({
          environmentId,
          input: {
            itemId,
            scope,
            projectIds: scope === "project" ? installDialog.projectIds : [],
            agentIds: scope === "agent" ? installDialog.agentIds : [],
          },
        });
        if (result._tag !== "Success") {
          reportInstallFailure(itemId, squashAtomCommandFailure(result));
          return;
        }
        setSnapshot(result.value as MarketplaceSnapshot);
        toastManager.add({
          type: "success",
          title: gt("Resource updated"),
          description:
            environmentLabel === null
              ? gt("Assignment and configuration were saved.")
              : gt("Assignment and configuration were saved on {machine}.", {
                  machine: environmentLabel,
                }),
        });
      } else {
        const result = await installCommand({ environmentId, input });
        if (result._tag !== "Success") {
          reportInstallFailure(itemId, squashAtomCommandFailure(result));
          return;
        }
        setSnapshot(result.value as MarketplaceSnapshot);
        notifyMarketplaceUpdated();
        toastManager.add({
          type: "success",
          title: gt("Installed"),
          description:
            environmentLabel === null
              ? gt("{name} is now available.", { name: item.name })
              : gt("{name} is now available on {machine}.", {
                  name: item.name,
                  machine: environmentLabel,
                }),
        });
        // A template is only useful with the skills it names, so install them with it.
        if (missingAgentTemplateDependencies(item, items).length > 0) {
          await installMissingDependencies(item);
        }
      }
      setInstallDialog((current) => finishInstallDialog(current, itemId));
    } catch (cause) {
      reportInstallFailure(itemId, cause);
    }
  };

  const runItemAction = async (itemId: string, action: () => Promise<unknown>) => {
    setItemBusy(itemId, true);
    try {
      await action();
    } catch (cause) {
      reportActionFailure(cause);
    } finally {
      setItemBusy(itemId, false);
    }
  };

  const toggleEnabled = async (item: MarketplaceItem, enabled: boolean) => {
    if (environmentId === null) return;
    const result = await setEnabledCommand({
      environmentId,
      input: { itemId: item.id, enabled },
    });
    if (result._tag === "Success") {
      setSnapshot(result.value as MarketplaceSnapshot);
      notifyMarketplaceUpdated();
      toastManager.add({
        type: "success",
        title: enabled ? gt("Enabled") : gt("Disabled"),
        description: item.name,
      });
    } else {
      toastManager.add({
        type: "error",
        title: gt("Could not change status"),
        description: (squashAtomCommandFailure(result) as Error).message,
      });
    }
  };

  const testItem = async (item: MarketplaceItem) => {
    if (environmentId === null) return;
    await runItemAction(item.id, async () => {
      const result = await testCommand({ environmentId, input: { itemId: item.id } });
      if (result._tag === "Success") {
        const tested = result.value;
        setSnapshot((current) =>
          current === null
            ? current
            : {
                ...current,
                items: current.items.map((entry) =>
                  entry.id === item.id && entry.installation !== null
                    ? {
                        ...entry,
                        installation: {
                          ...entry.installation,
                          health: tested.health,
                          healthMessage: tested.message,
                          accountLabel: tested.accountLabel,
                          tools: tested.tools,
                          lastCheckedAt: tested.checkedAt,
                        },
                      }
                    : entry,
                ),
              },
        );
        toastManager.add({
          type: tested.health === "error" ? "error" : "success",
          title: gt("Connection test"),
          description: tested.message ?? gt("Completed."),
        });
      } else {
        toastManager.add({
          type: "error",
          title: gt("Connection test failed"),
          description: (squashAtomCommandFailure(result) as Error).message,
        });
      }
    });
  };

  const updateItem = async (item: MarketplaceItem) => {
    if (environmentId === null) return;
    await runItemAction(item.id, async () => {
      const result = await updateCommand({ environmentId, input: { itemId: item.id } });
      if (result._tag === "Success") {
        setSnapshot(result.value as MarketplaceSnapshot);
        notifyMarketplaceUpdated();
        toastManager.add({ type: "success", title: gt("Updated"), description: item.name });
      } else {
        toastManager.add({
          type: "error",
          title: gt("Update failed"),
          description: (squashAtomCommandFailure(result) as Error).message,
        });
      }
    });
  };

  const uninstallItem = async (item: MarketplaceItem) => {
    if (environmentId === null || !canOperate) return;
    const message = gt('Uninstall "{name}"?', { name: item.name });
    const confirmed =
      (await requestConfirmDialog(message, { variant: "destructive" })) ?? window.confirm(message);
    if (!confirmed) return;
    await runItemAction(item.id, async () => {
      const result = await uninstallCommand({ environmentId, input: { itemId: item.id } });
      if (result._tag === "Success") {
        setSnapshot(result.value as MarketplaceSnapshot);
        notifyMarketplaceUpdated();
        setSelectedId(null);
        toastManager.add({ type: "success", title: gt("Uninstalled"), description: item.name });
      } else {
        toastManager.add({
          type: "error",
          title: gt("Uninstall failed"),
          description: (squashAtomCommandFailure(result) as Error).message,
        });
      }
    });
  };

  const toggleTool = async (item: MarketplaceItem, toolName: string, enabled: boolean) => {
    if (environmentId === null) return;
    const result = await setToolCommand({
      environmentId,
      input: { itemId: item.id, toolName, enabled },
    });
    if (result._tag === "Success") {
      setSnapshot(result.value as MarketplaceSnapshot);
      notifyMarketplaceUpdated();
    } else
      toastManager.add({
        type: "error",
        title: gt("Could not update tool"),
        description: (squashAtomCommandFailure(result) as Error).message,
      });
  };

  const installMissingDependencies = async (item: MarketplaceItem) => {
    if (environmentId === null || !canOperate) return;
    const missing = missingAgentTemplateDependencies(item, items);
    const results = [];
    setItemBusy(item.id, true);
    try {
      for (const dep of missing) {
        if (!items.some((entry) => entry.id === dep.id)) {
          results.push({ label: dep.label, error: gt("Not in the catalog") });
          continue;
        }
        try {
          const result = await installCommand({
            environmentId,
            input: {
              itemId: dep.id,
              scope: "global",
              projectIds: [],
              agentIds: [],
              configuration: [],
              credentials: [],
            },
          });
          if (result._tag === "Success") {
            setSnapshot(result.value as MarketplaceSnapshot);
            results.push({ label: dep.label, error: null });
          } else {
            const cause = squashAtomCommandFailure(result);
            results.push({
              label: dep.label,
              error: cause instanceof Error ? cause.message : gt("The operation did not complete."),
            });
          }
        } catch (cause) {
          results.push({
            label: dep.label,
            error: cause instanceof Error ? cause.message : gt("The operation did not complete."),
          });
        }
      }
    } finally {
      setItemBusy(item.id, false);
    }
    if (results.some((result) => result.error === null)) notifyMarketplaceUpdated();
    toastManager.add(dependencyInstallToast(results, m));
  };

  return (
    <SidebarInset className="h-dvh min-h-0 overflow-hidden overscroll-y-none">
      <div className="flex h-full min-h-0 min-w-0 flex-col bg-background">
        <div className="flex min-h-0 flex-1">
          <nav className="hidden w-56 shrink-0 border-e bg-background p-3 md:block">
            <div className="mb-4 flex items-start gap-2.5 border-b border-border/60 px-2 pb-4">
              <span className="mt-0.5 grid size-7 shrink-0 place-items-center rounded-lg border border-border/70 bg-muted/40">
                <StoreIcon className="size-4 text-muted-foreground" />
              </span>
              <div className="min-w-0">
                <h2 className="text-sm font-semibold">{gt("Marketplace")}</h2>
                <p className="mt-1 text-xs leading-5 text-muted-foreground">
                  {gt("Discover and manage capabilities for your agents")}
                </p>
              </div>
            </div>
            <div className="space-y-1">
              {SECTIONS.map((value) => {
                const count = sectionCount(value);
                return (
                  <button
                    key={value}
                    type="button"
                    onClick={() => setSection(value)}
                    className={cn(
                      "flex w-full items-center justify-between rounded-lg px-3 py-2 text-sm transition-colors",
                      section === value
                        ? "bg-accent text-accent-foreground"
                        : "text-muted-foreground hover:bg-accent/50 hover:text-foreground",
                    )}
                  >
                    <span>{m(MARKETPLACE_SECTION_LABELS[value])}</span>
                    {count !== null ? <span className="text-xs opacity-70">{count}</span> : null}
                  </button>
                );
              })}
            </div>
          </nav>

          <ScrollArea className="min-h-0 flex-1" observeContent>
            <WorkspacePageContainer width="expanded" className="gap-5">
              <div
                className="-mx-1 flex items-center gap-1 overflow-x-auto pb-1 md:hidden"
                role="group"
                aria-label={gt("Marketplace")}
              >
                {SECTIONS.map((value) => {
                  const count = sectionCount(value);
                  return (
                    <button
                      key={value}
                      type="button"
                      aria-pressed={section === value}
                      onClick={() => setSection(value)}
                      className={cn(
                        "flex shrink-0 items-center gap-1.5 rounded-full border px-3 py-1.5 text-xs transition-colors",
                        section === value
                          ? "border-primary/40 bg-primary/10 text-primary"
                          : "border-border/70 text-muted-foreground hover:border-border hover:text-foreground",
                      )}
                    >
                      <span>{m(MARKETPLACE_SECTION_LABELS[value])}</span>
                      {count !== null ? <span className="opacity-70">{count}</span> : null}
                    </button>
                  );
                })}
              </div>
              <div className="flex flex-col gap-4 md:flex-row md:items-end md:justify-between">
                <div className="space-y-1">
                  <h1 className="text-2xl font-semibold tracking-tight">
                    {m(MARKETPLACE_SECTION_LABELS[section])}
                  </h1>
                  <p className="max-w-2xl text-sm text-muted-foreground">
                    {section === "discover"
                      ? gt(
                          "Discover capabilities once, install them centrally, and selectively equip the agents that need them.",
                        )
                      : section === "installed"
                        ? gt(
                            "Manage connected and installed resources, health, assignments, and updates.",
                          )
                        : section === "updates"
                          ? gt("Resources with a newer catalog version.")
                          : m(MARKETPLACE_CATEGORY_DESCRIPTIONS[category ?? "integration"])}
                  </p>
                  <div className="flex flex-wrap items-center gap-2 pt-1 text-xs text-muted-foreground">
                    <span>{gt("Installing on")}</span>
                    {environments.length === 0 ? (
                      <span className="font-medium text-foreground">
                        {gt("No machines connected")}
                      </span>
                    ) : (
                      <Select
                        value={environmentId ?? undefined}
                        onValueChange={(value) => chooseEnvironment(value as EnvironmentId)}
                        items={environmentItems}
                      >
                        <SelectTrigger size="xs" className="w-52">
                          <SelectValue />
                        </SelectTrigger>
                        <SelectPopup>
                          {environments.map((environment) => (
                            <SelectItem
                              key={environment.environmentId}
                              value={environment.environmentId}
                            >
                              {environment.label}
                            </SelectItem>
                          ))}
                        </SelectPopup>
                      </Select>
                    )}
                  </div>
                </div>
                <div className="flex w-full flex-col gap-2 md:w-auto md:min-w-96">
                  <div className="relative">
                    <Input
                      value={query}
                      onChange={(event) => setQuery(event.target.value)}
                      placeholder={gt("Search marketplace")}
                    />
                  </div>
                  {tag !== null ? (
                    <div className="flex flex-wrap items-center gap-2">
                      <span className="inline-flex min-w-0 items-center gap-1.5 rounded-full border border-primary/40 bg-primary/10 px-2.5 py-1 text-xs text-primary">
                        <span className="min-w-0 truncate">{gt("Tag: {tag}", { tag })}</span>
                        <button
                          type="button"
                          onClick={() => setTag(null)}
                          aria-label={gt("Clear tag")}
                          className="rounded-full p-0.5 hover:bg-primary/20"
                        >
                          <XIcon className="size-3" />
                        </button>
                      </span>
                    </div>
                  ) : null}
                  {suggestions.length > 0 && query.trim().length >= 2 ? (
                    <div className="rounded-lg border border-border/70 bg-popover p-1 shadow-md">
                      {suggestions.map((item) => (
                        <button
                          key={item.id}
                          type="button"
                          onClick={() => setSelectedId(item.id)}
                          className="flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-sm hover:bg-accent"
                        >
                          <MarketplaceItemIcon
                            item={item}
                            className="size-6 rounded-md"
                            iconClassName="size-3.5"
                          />
                          <span className="min-w-0 flex-1 truncate">{item.name}</span>
                          <span className="text-xs text-muted-foreground">
                            {m(MARKETPLACE_CATEGORY_LABELS[item.category])}
                          </span>
                        </button>
                      ))}
                    </div>
                  ) : null}
                </div>
              </div>

              {loading ? (
                <div className="grid gap-4 sm:grid-cols-2 xl:grid-cols-3">
                  {Array.from({ length: 6 }, (_, index) => (
                    <div
                      key={index}
                      className="h-52 animate-pulse rounded-2xl border border-border/70 bg-muted/30"
                    />
                  ))}
                </div>
              ) : error !== null ? (
                <Empty className="min-h-72">
                  <EmptyHeader>
                    <EmptyMedia variant="icon">
                      <PlugZapIcon />
                    </EmptyMedia>
                    <EmptyTitle>{gt("Marketplace unavailable")}</EmptyTitle>
                    <EmptyDescription>{error}</EmptyDescription>
                  </EmptyHeader>
                  <EmptyContent>
                    <Button onClick={() => void load()}>{gt("Try again")}</Button>
                  </EmptyContent>
                </Empty>
              ) : (
                <>
                  {section === "installed" ? null : (
                    <div className="flex flex-wrap items-center gap-2">
                      <Select value={sort} onValueChange={(value) => setSort(value as typeof sort)}>
                        <SelectTrigger className="w-40">
                          <SelectValue />
                        </SelectTrigger>
                        <SelectPopup>
                          <SelectItem value="recommended">{gt("Recommended")}</SelectItem>
                          <SelectItem value="recent">{gt("Recently updated")}</SelectItem>
                          <SelectItem value="name">{gt("Name")}</SelectItem>
                          <SelectItem value="publisher">{gt("Publisher")}</SelectItem>
                        </SelectPopup>
                      </Select>
                      {tags.slice(0, 12).map((entry) => (
                        <button
                          key={entry}
                          type="button"
                          onClick={() => setTag(tag === entry ? null : entry)}
                          className={cn(
                            "rounded-full border px-2.5 py-1 text-xs transition-colors",
                            tag === entry
                              ? "border-primary/40 bg-primary/10 text-primary"
                              : "border-border/70 text-muted-foreground hover:border-border hover:text-foreground",
                          )}
                        >
                          {entry}
                        </button>
                      ))}
                      {tag !== null ? (
                        <button
                          type="button"
                          onClick={() => setTag(null)}
                          className="inline-flex items-center gap-1 rounded-full border border-primary/40 bg-primary/10 px-2.5 py-1 text-xs text-primary"
                        >
                          <XIcon className="size-3" />
                          {gt("Clear")}
                        </button>
                      ) : null}
                    </div>
                  )}
                  {filtered.length === 0 ? (
                    <Empty className="min-h-72">
                      <EmptyHeader>
                        <EmptyMedia variant="icon">
                          <StoreIcon />
                        </EmptyMedia>
                        <EmptyTitle>{gt("No resources found")}</EmptyTitle>
                        <EmptyDescription>
                          {gt("Try a different search, category, or tag.")}
                        </EmptyDescription>
                      </EmptyHeader>
                    </Empty>
                  ) : (
                    <div className="grid gap-4 sm:grid-cols-2 xl:grid-cols-3">
                      {filtered.map((item) => (
                        <MarketplaceItemCard
                          key={item.id}
                          item={item}
                          busy={busyItemIds.has(item.id)}
                          canInstall={canOperate}
                          onOpen={() => setSelectedId(item.id)}
                          onInstall={() => openInstall(item)}
                          onUninstall={() => void uninstallItem(item)}
                        />
                      ))}
                    </div>
                  )}
                </>
              )}
              {section === "installed" ? (
                // Everything installed outside the catalog too: the shared library (MCP servers
                // reach every supported harness; skills reach Claude Code, Kilo, OpenCode and Codex) and each project's
                // own skills and MCP servers.
                <div className="space-y-4">
                  <div className="space-y-1">
                    <h2 className="text-lg font-semibold tracking-tight">
                      {gt("Skills & MCP servers")}
                    </h2>
                    <p className="max-w-2xl text-sm text-muted-foreground">
                      {gt(
                        "Install once: MCP servers reach Claude Code, Codex, Cursor, OpenCode, Muse, and ACP agents, and skills reach Claude Code, Kilo, OpenCode, and Codex. Project skills and MCP servers only apply inside their project.",
                      )}
                    </p>
                  </div>
                  <AgentAssetsLibrary environmentId={environmentId} />
                </div>
              ) : null}
            </WorkspacePageContainer>
          </ScrollArea>
        </div>
      </div>

      <Dialog open={selectedItem !== null} onOpenChange={(open) => !open && setSelectedId(null)}>
        <DialogContent className="max-w-4xl">
          {selectedItem === null ? null : (
            <>
              <DialogHeader>
                {/* The action row stops before the dialog's close button (end-2 top-2). */}
                <div className="flex items-start gap-3 pe-8">
                  <MarketplaceItemIcon item={selectedItem} />
                  <div className="min-w-0 flex-1">
                    <DialogTitle>{selectedItem.name}</DialogTitle>
                    <DialogDescription>
                      {selectedItem.publisher}
                      {selectedItem.version === null ? null : ` · v${selectedItem.version}`}
                      {selectedItem.updatedAt === null
                        ? null
                        : ` · ${new Date(selectedItem.updatedAt).toLocaleDateString(locale)}`}
                    </DialogDescription>
                  </div>
                  <Badge variant="outline">
                    {m(MARKETPLACE_CATEGORY_LABELS[selectedItem.category])}
                  </Badge>
                </div>
              </DialogHeader>
              <ScrollArea className="max-h-[70vh]">
                <div className="space-y-6">
                  <p className="text-sm leading-6 text-foreground">{selectedItem.description}</p>

                  <section className="space-y-2">
                    <h3 className="text-sm font-semibold">{gt("Capabilities")}</h3>
                    <div className="flex flex-wrap gap-2">
                      {selectedItem.capabilities.map((capability) => (
                        <Badge key={capability} variant="outline">
                          {capability}
                        </Badge>
                      ))}
                    </div>
                  </section>

                  <section className="space-y-2">
                    <h3 className="text-sm font-semibold">{gt("Compatibility")}</h3>
                    <p className="text-sm text-muted-foreground">
                      {selectedItem.compatibility.platforms.join(", ")}
                      {selectedItem.compatibility.harnesses.length === 0
                        ? null
                        : ` · ${selectedItem.compatibility.harnesses.join(", ")}`}
                    </p>
                    {selectedItem.compatibility.notes === null ? null : (
                      <p className="text-xs text-muted-foreground">
                        {selectedItem.compatibility.notes}
                      </p>
                    )}
                  </section>

                  {selectedItem.permissions.length > 0 ? (
                    <section className="space-y-2">
                      <h3 className="text-sm font-semibold">{gt("Permissions")}</h3>
                      <div className="space-y-2">
                        {selectedItem.permissions.map((permission) => (
                          <div
                            key={permission.id}
                            className="rounded-lg border border-border/70 bg-muted/20 px-3 py-2"
                          >
                            <div className="flex items-center gap-2">
                              <ShieldCheckIcon className="size-3.5 text-muted-foreground" />
                              <span className="text-sm font-medium">{permission.label}</span>
                              {permission.sensitive ? (
                                <Badge variant="warning" size="sm">
                                  {gt("Sensitive")}
                                </Badge>
                              ) : null}
                            </div>
                            <p className="mt-1 text-xs text-muted-foreground">
                              {permission.description}
                            </p>
                          </div>
                        ))}
                      </div>
                    </section>
                  ) : null}

                  {selectedItem.integration !== null ? (
                    <section className="space-y-2">
                      <h3 className="text-sm font-semibold">{gt("Integration details")}</h3>
                      <p className="text-sm text-muted-foreground">
                        {gt("Authentication: {methods}", {
                          methods: selectedItem.integration.authMethods.join(", "),
                        })}
                      </p>
                      <p className="text-sm text-muted-foreground">
                        {gt("Capabilities: {capabilities}", {
                          capabilities: selectedItem.integration.capabilities.join(", "),
                        })}
                      </p>
                      {selectedItem.integration.docsUrl === null ? null : (
                        <a
                          className="inline-flex items-center gap-1 text-sm text-primary hover:underline"
                          href={selectedItem.integration.docsUrl}
                          rel="noreferrer"
                          target="_blank"
                        >
                          {gt("Documentation")}
                          <ExternalLinkIcon className="size-3.5" />
                        </a>
                      )}
                    </section>
                  ) : null}

                  {selectedItem.mcp !== null ? (
                    <section className="space-y-3">
                      <h3 className="text-sm font-semibold">{gt("MCP details")}</h3>
                      <div className="grid gap-2 text-sm text-muted-foreground sm:grid-cols-2">
                        <p>
                          {gt("Transport: {transport}", { transport: selectedItem.mcp.transport })}
                        </p>
                        <p>
                          {gt("Command: {command}", {
                            command: selectedItem.mcp.command ?? gt("Remote"),
                          })}
                        </p>
                      </div>
                      {selectedItem.mcp.args.length > 0 ? (
                        <code className="block rounded-lg bg-muted/50 px-3 py-2 font-mono text-xs">
                          {selectedItem.mcp.command} {selectedItem.mcp.args.join(" ")}
                        </code>
                      ) : null}
                      {selectedItem.mcp.requiredEnv.length > 0 ? (
                        <div className="space-y-1">
                          <h4 className="text-xs font-semibold uppercase tracking-wide text-muted-foreground">
                            {gt("Required environment")}
                          </h4>
                          {selectedItem.mcp.requiredEnv.map((field) => (
                            <p key={field.key} className="text-sm text-muted-foreground">
                              {field.label} ({field.key})
                            </p>
                          ))}
                        </div>
                      ) : null}
                      {selectedItem.mcp.tools.length > 0 ? (
                        <div className="space-y-1">
                          <h4 className="text-xs font-semibold uppercase tracking-wide text-muted-foreground">
                            {gt("Tools")}
                          </h4>
                          <div className="flex flex-wrap gap-1.5">
                            {selectedItem.mcp.tools.map((tool) => (
                              <Badge key={tool.name} variant="outline">
                                {tool.name}
                              </Badge>
                            ))}
                          </div>
                        </div>
                      ) : null}
                      {selectedItem.mcp.installInstructions === null ? null : (
                        <p className="text-xs text-muted-foreground">
                          {selectedItem.mcp.installInstructions}
                        </p>
                      )}
                    </section>
                  ) : null}

                  {selectedItem.skill !== null ? (
                    <section className="space-y-2">
                      <h3 className="text-sm font-semibold">{gt("Skill details")}</h3>
                      <p className="text-sm text-muted-foreground">
                        {gt("Format: {format}", { format: selectedItem.skill.format })} ·{" "}
                        {gt("Environments: {environments}", {
                          environments: selectedItem.skill.environments.join(", "),
                        })}
                      </p>
                      {selectedItem.skill.dependencies.length > 0 ? (
                        <p className="text-sm text-muted-foreground">
                          {gt("Dependencies: {dependencies}", {
                            dependencies: selectedItem.skill.dependencies.join(", "),
                          })}
                        </p>
                      ) : null}
                      <div className="rounded-lg border border-border/70 bg-muted/20 p-3">
                        <p className="mb-2 text-xs font-semibold uppercase tracking-wide text-muted-foreground">
                          {selectedItem.skill.files[0]?.path ?? msg("SKILL.md")}
                        </p>
                        <pre className="max-h-72 overflow-auto whitespace-pre-wrap text-xs leading-5">
                          {selectedItem.skill.files[0]?.contents ?? ""}
                        </pre>
                      </div>
                    </section>
                  ) : null}

                  {selectedItem.agentTemplate !== null ? (
                    <section className="space-y-3">
                      <h3 className="text-sm font-semibold">{gt("Agent template details")}</h3>
                      <div className="grid gap-2 text-sm text-muted-foreground sm:grid-cols-2">
                        <p>{gt("Role: {role}", { role: selectedItem.agentTemplate.role })}</p>
                        <p>
                          {gt("Recommended tools: {tools}", {
                            tools:
                              selectedItem.agentTemplate.recommendedTools.join(", ") || gt("None"),
                          })}
                        </p>
                        <p>
                          {gt("Recommended model: {model}", {
                            model:
                              selectedItem.agentTemplate.recommendedModel ?? gt("Any compatible"),
                          })}
                        </p>
                        <p>
                          {gt("Recommended harness: {harness}", {
                            harness:
                              selectedItem.agentTemplate.recommendedHarness ?? gt("Any compatible"),
                          })}
                        </p>
                      </div>
                      <p className="text-sm text-muted-foreground">
                        {gt("Execution behavior: {behavior}", {
                          behavior: selectedItem.agentTemplate.executionBehavior,
                        })}
                      </p>
                      {agentTemplateDependencies(selectedItem, items).length > 0 ? (
                        <div className="space-y-2">
                          <h4 className="text-xs font-semibold uppercase tracking-wide text-muted-foreground">
                            {gt("Dependencies")}
                          </h4>
                          {agentTemplateDependencies(selectedItem, items).map((dependency) => (
                            <div
                              key={dependency.id}
                              className="flex items-center justify-between rounded-lg border border-border/70 px-3 py-2 text-sm"
                            >
                              <span>{dependency.label}</span>
                              <Badge
                                variant={dependency.installed ? "success" : "warning"}
                                size="sm"
                              >
                                {dependency.installed ? gt("Installed") : gt("Missing")}
                              </Badge>
                            </div>
                          ))}
                          {agentTemplateDependencies(selectedItem, items).some(
                            (dependency) => !dependency.installed,
                          ) ? (
                            <Button
                              size="sm"
                              variant="outline"
                              onClick={() => void installMissingDependencies(selectedItem)}
                              disabled={!canOperate || busyItemIds.has(selectedItem.id)}
                            >
                              {gt("Install missing dependencies")}
                            </Button>
                          ) : null}
                        </div>
                      ) : null}
                      <details className="rounded-lg border border-border/70 bg-muted/20 p-3">
                        <summary className="cursor-pointer text-xs font-semibold uppercase tracking-wide text-muted-foreground">
                          {gt("Instructions")}
                        </summary>
                        <pre className="mt-2 max-h-72 overflow-auto whitespace-pre-wrap text-xs leading-5">
                          {selectedItem.agentTemplate.instructions}
                        </pre>
                      </details>
                    </section>
                  ) : null}

                  {selectedItem.installation !== null ? (
                    <section className="space-y-3 rounded-xl border border-border/70 bg-muted/20 p-4">
                      <div className="flex flex-wrap items-center justify-between gap-3">
                        <div>
                          <h3 className="text-sm font-semibold">{gt("Installation")}</h3>
                          <p className="text-xs text-muted-foreground">
                            {gt("Installed {date}", {
                              date: new Date(selectedItem.installation.installedAt).toLocaleString(
                                locale,
                              ),
                            })}
                          </p>
                        </div>
                        <Badge variant={statusVariant(selectedItem.installation)}>
                          {m(statusLabel(selectedItem.installation))}
                        </Badge>
                      </div>
                      <div className="grid gap-2 text-xs text-muted-foreground sm:grid-cols-2">
                        <p>
                          {gt("Version: {version}", {
                            version: selectedItem.installation.version ?? gt("Unknown"),
                          })}
                        </p>
                        {marketplaceScopeEnforced(selectedItem.category) ? (
                          <p>
                            {gt("Scope: {scope}", {
                              scope: installedScopeLabel(selectedItem.installation, m),
                            })}
                          </p>
                        ) : null}
                        <p>
                          {gt("Updated: {date}", {
                            date: new Date(selectedItem.installation.updatedAt).toLocaleString(
                              locale,
                            ),
                          })}
                        </p>
                        {selectedItem.installation.accountLabel === null ? null : (
                          <p>
                            {gt("Account: {account}", {
                              account: selectedItem.installation.accountLabel,
                            })}
                          </p>
                        )}
                      </div>
                      {selectedItem.installation.healthMessage === null ? null : (
                        <p className="text-sm text-muted-foreground">
                          {selectedItem.installation.healthMessage}
                        </p>
                      )}
                      {selectedItem.installation.tools.length > 0 ? (
                        <div className="space-y-2">
                          <h4 className="text-xs font-semibold uppercase tracking-wide text-muted-foreground">
                            {gt("Discovered tools")}
                          </h4>
                          <div className="space-y-2">
                            {selectedItem.installation.tools.map((tool) => (
                              <label
                                key={tool.name}
                                className="flex items-center justify-between gap-3 rounded-lg border border-border/70 px-3 py-2"
                              >
                                <span className="min-w-0">
                                  <span className="block truncate text-sm font-medium">
                                    {tool.name}
                                  </span>
                                  {tool.description === null ? null : (
                                    <span className="block truncate text-xs text-muted-foreground">
                                      {tool.description}
                                    </span>
                                  )}
                                </span>
                                <Switch
                                  checked={tool.enabled}
                                  disabled={!canOperate}
                                  onCheckedChange={(checked) =>
                                    void toggleTool(selectedItem, tool.name, checked)
                                  }
                                />
                              </label>
                            ))}
                          </div>
                        </div>
                      ) : null}
                      <div className="flex flex-wrap gap-2">
                        <Button
                          size="sm"
                          variant="outline"
                          onClick={() => void testItem(selectedItem)}
                          disabled={!canOperate || busyItemIds.has(selectedItem.id)}
                        >
                          {busyItemIds.has(selectedItem.id) ? (
                            <RefreshCcwIcon className="size-3.5 animate-spin" />
                          ) : null}
                          {gt("Test")}
                        </Button>
                        <Button
                          size="sm"
                          variant="outline"
                          onClick={() => openInstall(selectedItem)}
                          disabled={!canOperate}
                        >
                          <Settings2Icon className="size-3.5" />
                          {gt("Configure")}
                        </Button>
                        {marketplaceScopeApplies(selectedItem) ? (
                          <Button
                            size="sm"
                            variant="outline"
                            onClick={() =>
                              void toggleEnabled(selectedItem, !selectedItem.installation?.enabled)
                            }
                            disabled={!canOperate || busyItemIds.has(selectedItem.id)}
                          >
                            {selectedItem.installation?.enabled ? gt("Disable") : gt("Enable")}
                          </Button>
                        ) : null}
                        {selectedItem.installation.updateAvailable ? (
                          <Button
                            size="sm"
                            onClick={() => void updateItem(selectedItem)}
                            disabled={!canOperate || busyItemIds.has(selectedItem.id)}
                          >
                            {gt("Update")}
                          </Button>
                        ) : null}
                        <Button
                          size="sm"
                          variant="destructive"
                          onClick={() => void uninstallItem(selectedItem)}
                          disabled={!canOperate || busyItemIds.has(selectedItem.id)}
                        >
                          {gt("Uninstall")}
                        </Button>
                      </div>
                    </section>
                  ) : (
                    <div className="flex flex-wrap gap-2">
                      <Button onClick={() => openInstall(selectedItem)} disabled={!canOperate}>
                        {m(installLabel(selectedItem))}
                      </Button>
                    </div>
                  )}

                  <section className="flex flex-wrap gap-3 text-xs text-muted-foreground">
                    {selectedItem.sourceUrl === null ? null : (
                      <a
                        className="inline-flex items-center gap-1 hover:text-foreground"
                        href={selectedItem.sourceUrl}
                        rel="noreferrer"
                        target="_blank"
                      >
                        {gt("Source")} <ExternalLinkIcon className="size-3" />
                      </a>
                    )}
                    {selectedItem.repositoryUrl === null ? null : (
                      <a
                        className="inline-flex items-center gap-1 hover:text-foreground"
                        href={selectedItem.repositoryUrl}
                        rel="noreferrer"
                        target="_blank"
                      >
                        {gt("Repository")} <ExternalLinkIcon className="size-3" />
                      </a>
                    )}
                    {selectedItem.tags.map((entry) => (
                      <button
                        key={entry}
                        type="button"
                        onClick={() => setTag(entry)}
                        className="rounded-full border border-border/70 px-2 py-0.5 hover:border-border hover:text-foreground"
                      >
                        {entry}
                      </button>
                    ))}
                  </section>
                </div>
              </ScrollArea>
              <DialogFooter>
                {selectedItem.installation !== null ? (
                  <>
                    {marketplaceScopeApplies(selectedItem) ? (
                      <Button
                        variant="outline"
                        onClick={() =>
                          void toggleEnabled(selectedItem, !selectedItem.installation?.enabled)
                        }
                        disabled={!canOperate || busyItemIds.has(selectedItem.id)}
                      >
                        {selectedItem.installation?.enabled ? gt("Disable") : gt("Enable")}
                      </Button>
                    ) : null}
                    <Button
                      variant="destructive"
                      onClick={() => void uninstallItem(selectedItem)}
                      disabled={!canOperate || busyItemIds.has(selectedItem.id)}
                    >
                      {gt("Uninstall")}
                    </Button>
                  </>
                ) : null}
                <Button variant="outline" onClick={() => setSelectedId(null)}>
                  {gt("Close")}
                </Button>
              </DialogFooter>
            </>
          )}
        </DialogContent>
      </Dialog>

      <Dialog
        open={installDialog !== null}
        onOpenChange={(open) => {
          if (!open) setInstallDialog(null);
        }}
      >
        <DialogContent className="max-w-2xl">
          <DialogHeader>
            <DialogTitle>
              {installTarget === null
                ? gt("Install")
                : installTarget.installation === null
                  ? gt("Install {name}", { name: installTarget.name })
                  : gt("Configure {name}", { name: installTarget.name })}
            </DialogTitle>
            <DialogDescription>
              {installTarget === null ? null : installTarget.summary}
            </DialogDescription>
          </DialogHeader>
          {installDialog?.error == null ? null : (
            <div
              className="rounded-lg border border-destructive/40 bg-destructive/10 px-3 py-2 text-sm text-destructive"
              role="alert"
            >
              <p className="font-medium">{gt("Marketplace action failed")}</p>
              <p className="mt-0.5 break-words">{installDialog.error}</p>
            </div>
          )}
          <ScrollArea className="max-h-[70vh]">
            <div className="space-y-4">
              {installTarget !== null &&
              agentTemplateDependencies(installTarget, items).length > 0 ? (
                <div className="space-y-2">
                  <h4 className="text-xs font-semibold uppercase tracking-wide text-muted-foreground">
                    {gt("Dependencies")}
                  </h4>
                  {agentTemplateDependencies(installTarget, items).map((dependency) => (
                    <div
                      key={dependency.id}
                      className="flex items-center justify-between rounded-lg border border-border/70 px-3 py-2 text-sm"
                    >
                      <span>{dependency.label}</span>
                      <Badge variant={dependency.installed ? "success" : "warning"} size="sm">
                        {dependency.installed ? gt("Installed") : gt("Missing")}
                      </Badge>
                    </div>
                  ))}
                </div>
              ) : null}
              {credentialFields.map((field) => {
                const configured = (
                  installTarget?.installation?.configuredCredentialKeys ?? []
                ).includes(field.key);
                const isCleared = installDialog?.clearedCredentialKeys.has(field.key) ?? false;
                return (
                  <label key={field.key} className="block space-y-1.5">
                    <span className="text-sm font-medium">
                      {field.label}
                      {configured ? (
                        <span className="ml-1.5 inline-flex items-center rounded bg-muted px-1.5 py-0.5 text-xs text-muted-foreground">
                          {gt("Saved")}
                        </span>
                      ) : null}
                      {isCleared ? (
                        <span className="ml-1.5 inline-flex items-center rounded bg-destructive/10 px-1.5 py-0.5 text-xs text-destructive">
                          {gt("Will be removed")}
                        </span>
                      ) : null}
                    </span>
                    {field.description === null ? null : (
                      <span className="block text-xs text-muted-foreground">
                        {field.description}
                      </span>
                    )}
                    <div className="flex items-center gap-2">
                      <Input
                        type={field.secret ? "password" : "text"}
                        value={installDialog?.credentials[field.key] ?? ""}
                        onChange={(event) =>
                          updateInstallDialog({
                            credentials: {
                              ...installDialog?.credentials,
                              [field.key]: event.target.value,
                            },
                          })
                        }
                        placeholder={
                          configured && (installDialog?.credentials[field.key] ?? "") === ""
                            ? gt("Leave blank to keep the saved value")
                            : (field.placeholder ?? undefined)
                        }
                      />
                      {configured && !isCleared ? (
                        <button
                          type="button"
                          onClick={() =>
                            setInstallDialog((current) =>
                              toggleClearedCredentialKey(current, field.key),
                            )
                          }
                          className="shrink-0 rounded-md p-1.5 text-muted-foreground hover:bg-destructive/10 hover:text-destructive"
                          aria-label={gt("Remove {label}", { label: field.label })}
                        >
                          <XIcon className="size-3.5" />
                        </button>
                      ) : isCleared ? (
                        <button
                          type="button"
                          onClick={() =>
                            setInstallDialog((current) =>
                              toggleClearedCredentialKey(current, field.key),
                            )
                          }
                          className="shrink-0 rounded-md p-1.5 text-muted-foreground hover:bg-accent hover:text-foreground"
                          aria-label={gt("Keep {label}", { label: field.label })}
                        >
                          <CheckIcon className="size-3.5" />
                        </button>
                      ) : null}
                    </div>
                  </label>
                );
              })}

              {installDialog !== null && marketplaceScopeEnforced(installDialog.item.category) ? (
                <>
                  <div className="space-y-2">
                    <label className="text-sm font-medium">{gt("Scope")}</label>
                    <Select
                      value={installDialog?.scope ?? "global"}
                      onValueChange={(value) =>
                        updateInstallDialog({ scope: value as MarketplaceInstallScope })
                      }
                    >
                      <SelectTrigger>
                        <SelectValue />
                      </SelectTrigger>
                      <SelectPopup>
                        <SelectItem value="global">{gt("Global")}</SelectItem>
                        <SelectItem value="project">{gt("Project")}</SelectItem>
                        <SelectItem value="agent">{gt("Agent-specific")}</SelectItem>
                      </SelectPopup>
                    </Select>
                  </div>

                  {installDialog?.scope === "project" ? (
                    <div className="space-y-2">
                      <p className="text-sm font-medium">{gt("Projects")}</p>
                      {projectOptions.length === 0 ? (
                        <p className="text-xs text-muted-foreground">
                          {gt("No projects available.")}
                        </p>
                      ) : (
                        <div className="max-h-48 space-y-2 overflow-auto rounded-lg border border-border/70 p-3">
                          {projectOptions.map((project) => (
                            <label key={project.id} className="flex items-center gap-2 text-sm">
                              <input
                                checked={(installDialog?.projectIds ?? []).includes(project.id)}
                                onChange={(event) => {
                                  const current = installDialog?.projectIds ?? [];
                                  updateInstallDialog({
                                    projectIds: event.target.checked
                                      ? [...current, project.id]
                                      : current.filter((id) => id !== project.id),
                                  });
                                }}
                                type="checkbox"
                              />
                              {project.label}
                            </label>
                          ))}
                        </div>
                      )}
                    </div>
                  ) : null}

                  {installDialog?.scope === "agent" ? (
                    <div className="space-y-2">
                      <p className="text-sm font-medium">{gt("Agents")}</p>
                      {agentOptions.length === 0 ? (
                        <p className="text-xs text-muted-foreground">
                          {gt("No agent providers available.")}
                        </p>
                      ) : (
                        <div className="max-h-48 space-y-2 overflow-auto rounded-lg border border-border/70 p-3">
                          {agentOptions.map((agent) => (
                            <label key={agent.id} className="flex items-center gap-2 text-sm">
                              <input
                                checked={(installDialog?.agentIds ?? []).includes(agent.id)}
                                onChange={(event) => {
                                  const current = installDialog?.agentIds ?? [];
                                  updateInstallDialog({
                                    agentIds: event.target.checked
                                      ? [...current, agent.id]
                                      : current.filter((id) => id !== agent.id),
                                  });
                                }}
                                type="checkbox"
                              />
                              {agent.label}
                            </label>
                          ))}
                        </div>
                      )}
                    </div>
                  ) : null}
                </>
              ) : null}
            </div>
          </ScrollArea>
          <DialogFooter>
            <Button variant="outline" onClick={() => setInstallDialog(null)}>
              {gt("Cancel")}
            </Button>
            <Button disabled={canSubmit === false} onClick={() => void submitInstall()}>
              {installDialog?.submitting === true ? (
                <RefreshCcwIcon className="size-3.5 animate-spin" />
              ) : (
                <CheckIcon className="size-3.5" />
              )}
              {installTarget?.installation === null ? gt("Install") : gt("Save")}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </SidebarInset>
  );
}

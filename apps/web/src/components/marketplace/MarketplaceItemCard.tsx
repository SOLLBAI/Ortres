import {
  BadgeCheckIcon,
  BlocksIcon,
  BotIcon,
  BoxesIcon,
  BrainIcon,
  BugIcon,
  ClipboardListIcon,
  FileTextIcon,
  GithubIcon,
  GitlabIcon,
  LayersIcon,
  ListTreeIcon,
  NetworkIcon,
  NotebookTextIcon,
  PanelsTopLeftIcon,
  PlugZapIcon,
  ScanSearchIcon,
  SendIcon,
  ServerIcon,
  ShieldCheckIcon,
  SlackIcon,
  WorkflowIcon,
  type LucideIcon,
} from "lucide-react";
import type { MarketplaceItem } from "@ortres/contracts";
import { useGT, useMessages } from "gt-react";

import { cn } from "~/lib/utils";
import { Badge } from "../ui/badge";
import { Button } from "../ui/button";
import { Spinner } from "../ui/spinner";
import { installLabel, marketplaceCategoryLabel, statusLabel, statusVariant } from "./presentation";
import { marketplaceReach } from "./marketplace.logic";

const ITEM_ICONS: Readonly<Record<string, LucideIcon>> = {
  github: GithubIcon,
  gitlab: GitlabIcon,
  slack: SlackIcon,
  discord: BoxesIcon,
  send: SendIcon,
  notebook: NotebookTextIcon,
  layers: LayersIcon,
  brain: BrainIcon,
  "list-tree": ListTreeIcon,
  boxes: BoxesIcon,
  "scan-search": ScanSearchIcon,
  "panels-top-left": PanelsTopLeftIcon,
  bug: BugIcon,
  "file-text": FileTextIcon,
  server: ServerIcon,
  network: NetworkIcon,
  "badge-check": BadgeCheckIcon,
  "shield-check": ShieldCheckIcon,
  workflow: WorkflowIcon,
  "clipboard-list": ClipboardListIcon,
  "plug-zap": PlugZapIcon,
  blocks: BlocksIcon,
  bot: BotIcon,
};

export function MarketplaceItemIcon({
  item,
  className,
  iconClassName,
}: {
  item: MarketplaceItem;
  className?: string;
  iconClassName?: string;
}) {
  const Icon = ITEM_ICONS[item.icon] ?? BoxesIcon;
  return (
    <span
      className={cn(
        "grid size-10 shrink-0 place-items-center rounded-xl border border-white/8 shadow-xs",
        className,
      )}
      style={{
        backgroundColor: `color-mix(in srgb, ${item.accent} 14%, transparent)`,
        color: item.accent,
      }}
    >
      <Icon aria-hidden className={cn("size-5", iconClassName)} />
    </span>
  );
}

export function MarketplaceItemCard({
  item,
  busy,
  canInstall,
  onOpen,
  onInstall,
  onUninstall,
}: {
  item: MarketplaceItem;
  busy: boolean;
  canInstall: boolean;
  onOpen: () => void;
  onInstall: () => void;
  onUninstall?: () => void;
}) {
  const gt = useGT();
  const m = useMessages();
  const installation = item.installation;
  const isInstalled = installation !== null;
  const reach = marketplaceReach(item);

  return (
    <article
      className="group relative flex min-h-52 cursor-pointer flex-col rounded-2xl border border-border/70 bg-card/60 p-4 text-left shadow-xs outline-none transition-[border-color,background-color,transform,box-shadow] duration-200 hover:-translate-y-0.5 hover:border-border hover:bg-card hover:shadow-md/10 focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring/60"
      onClick={onOpen}
      onKeyDown={(event) => {
        if (event.key === "Enter" || event.key === " ") {
          event.preventDefault();
          onOpen();
        }
      }}
      role="button"
      tabIndex={0}
    >
      <div className="flex items-start gap-3">
        <MarketplaceItemIcon item={item} />
        <div className="min-w-0 flex-1">
          <div className="flex min-w-0 items-start gap-2">
            <div className="min-w-0 flex-1">
              <h3 className="truncate text-sm font-semibold tracking-tight text-foreground">
                {item.name}
              </h3>
              <p className="mt-0.5 truncate text-xs text-muted-foreground">
                {item.publisher}
                {item.version === null ? null : <span> · v{item.version}</span>}
              </p>
            </div>
            {installation === null ? (
              <Badge className="mt-0.5" size="sm" variant="outline">
                {m(marketplaceCategoryLabel(item.category))}
              </Badge>
            ) : (
              <Badge className="mt-0.5" size="sm" variant={statusVariant(installation)}>
                {m(statusLabel(installation))}
              </Badge>
            )}
          </div>
        </div>
      </div>

      <p className="mt-3 line-clamp-2 text-sm leading-5 text-muted-foreground">{item.summary}</p>

      <div className="mt-auto flex flex-wrap gap-1.5 pt-4">
        {item.capabilities.slice(0, 2).map((capability) => (
          <span
            className="rounded-md bg-muted/50 px-1.5 py-0.5 text-2xs text-muted-foreground"
            key={capability}
          >
            {capability}
          </span>
        ))}
      </div>

      <div className="mt-3 flex items-center justify-between gap-3 border-t border-border/60 pt-3">
        <span className="min-w-0 truncate text-2xs text-muted-foreground/80">
          {gt("{count, plural, one {{count} harness} other {{count} harnesses}}", {
            count: reach.count,
          })}
          {reach.label.length === 0 ? null : ` · ${reach.label}`}
        </span>
        <span className="flex shrink-0 items-center gap-1.5">
          {isInstalled && onUninstall !== undefined ? (
            <Button
              disabled={busy || !canInstall}
              onClick={(event) => {
                event.stopPropagation();
                onUninstall();
              }}
              size="xs"
              variant="ghost-destructive"
            >
              {gt("Uninstall")}
            </Button>
          ) : null}
          <Button
            disabled={busy || (!isInstalled && !canInstall)}
            onClick={(event) => {
              event.stopPropagation();
              if (isInstalled) onOpen();
              else onInstall();
            }}
            size="xs"
            variant={isInstalled ? "outline" : "secondary"}
          >
            {busy ? <Spinner className="size-3" /> : null}
            {isInstalled ? gt("Manage") : m(installLabel(item))}
          </Button>
        </span>
      </div>
    </article>
  );
}

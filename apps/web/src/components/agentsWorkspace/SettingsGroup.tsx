import { ChevronDownIcon } from "lucide-react";
import type { ReactNode } from "react";

import { Badge } from "../ui/badge";

const GROUP_LABEL_CLASS = "text-sm font-semibold text-foreground";
const HINT_CLASS = "text-xs leading-relaxed text-muted-foreground";

/**
 * One box of related settings, with a heading, so the groups read apart. A collapsible group
 * opens on its heading, so the panel leads with the choices most teams change. `status` says
 * what a folded group holds that the user should know about.
 */
export function SettingsGroup({
  title,
  hint,
  collapsible = false,
  status,
  children,
}: {
  title: string;
  hint?: string;
  collapsible?: boolean;
  status?: { label: string; invalid?: boolean } | undefined;
  children: ReactNode;
}) {
  const heading = (
    <span className="grid min-w-0 gap-0.5">
      <h4 className={GROUP_LABEL_CLASS}>{title}</h4>
      {hint === undefined ? null : <span className={HINT_CLASS}>{hint}</span>}
    </span>
  );
  if (collapsible) {
    return (
      <details className="group rounded-xl border border-border bg-card/40">
        <summary className="flex cursor-pointer list-none items-start justify-between gap-3 rounded-xl p-3.5 hover:bg-muted/40 [&::-webkit-details-marker]:hidden">
          {heading}
          <span className="ms-auto flex shrink-0 items-center gap-2">
            {status === undefined ? null : (
              <Badge variant={status.invalid ? "error" : "secondary"}>{status.label}</Badge>
            )}
            <ChevronDownIcon
              aria-hidden
              className="size-4 text-muted-foreground transition-transform group-open:rotate-180"
            />
          </span>
        </summary>
        <div className="flex min-w-0 flex-col gap-5 px-3.5 pb-3.5">{children}</div>
      </details>
    );
  }
  return (
    <section className="flex min-w-0 flex-col gap-4 rounded-xl border border-border bg-card/40 p-3.5">
      <header>{heading}</header>
      {children}
    </section>
  );
}

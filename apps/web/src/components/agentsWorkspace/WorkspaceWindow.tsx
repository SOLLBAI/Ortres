import type { ReactNode } from "react";

import { cn } from "~/lib/utils";

/**
 * The frame shared by the create form and Agent details: a left rail with a title and its
 * items, next to a scrolling content column with a header and a footer. Below `sm` the rail
 * folds away and the caller's content supplies its own tabs, so the window can go full screen.
 */
export function WorkspaceWindow({ rail, children }: { rail: ReactNode; children: ReactNode }) {
  return (
    <div className="relative flex min-h-0 flex-1">
      <nav className="hidden w-56 shrink-0 flex-col border-e border-foreground/15 bg-muted/30 p-3 sm:flex">
        {rail}
      </nav>
      <div className="flex min-h-0 min-w-0 flex-1 flex-col">{children}</div>
    </div>
  );
}

/** The rail's identity block: an icon or avatar, a title, and one line of guidance. */
export function WorkspaceRailHeader({
  icon,
  title,
  hint,
}: {
  icon: ReactNode;
  title: ReactNode;
  hint: ReactNode;
}) {
  return (
    <div className="mb-4 flex items-start gap-2.5 border-b border-border/60 px-1 pb-4">
      {icon}
      <div className="min-w-0">
        <p className="text-sm font-semibold">{title}</p>
        <p className="mt-0.5 text-3xs leading-relaxed text-muted-foreground">{hint}</p>
      </div>
    </div>
  );
}

/** One rail row: a leading marker, an optional icon, and a label. */
export function WorkspaceRailItem({
  active,
  onClick,
  leading,
  icon,
  children,
}: {
  active: boolean;
  onClick: () => void;
  leading: ReactNode;
  icon?: ReactNode;
  children: ReactNode;
}) {
  return (
    <button
      type="button"
      aria-current={active ? "step" : undefined}
      className={cn(
        "flex w-full items-center gap-2 rounded-lg px-2 py-1.5 text-left text-xs transition-colors",
        active
          ? "bg-accent text-foreground"
          : "text-muted-foreground hover:bg-accent/60 hover:text-foreground",
      )}
      onClick={onClick}
    >
      {leading}
      {icon}
      <span className="truncate">{children}</span>
    </button>
  );
}

/** The window's action row, kept at the bottom of the content column. */
export function WorkspaceWindowFooter({ children }: { children: ReactNode }) {
  return (
    <footer className="flex h-14 shrink-0 items-center gap-2 border-t border-border px-4">
      {children}
    </footer>
  );
}

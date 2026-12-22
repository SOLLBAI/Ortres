import type { ReactNode } from "react";

/** One part of the team panel, set apart by a wide band instead of a thin line. */
export function PanelSection({
  title,
  action,
  children,
}: {
  title?: ReactNode;
  action?: ReactNode;
  children: ReactNode;
}) {
  return (
    <section className="border-t-8 border-muted px-4 py-4">
      {title === undefined ? null : (
        <div className="mb-2 flex min-h-7 items-center justify-between gap-2">
          <h3 className="text-sm font-semibold">{title}</h3>
          {action}
        </div>
      )}
      {children}
    </section>
  );
}

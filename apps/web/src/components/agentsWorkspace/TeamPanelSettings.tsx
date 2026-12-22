import { T, useGT } from "gt-react";
import type { ComponentProps, ReactNode } from "react";

import { DeputyModeMenu } from "./DeputyModeMenu";
import { plansPatch, plansPolicy } from "./managerPackage";
import { TeamAccessMenu } from "./TeamAccessMenu";
import { PanelSection } from "./TeamPanelSection";
import type { WorkspaceGroup } from "./types";

export type TeamPanelAccess = Omit<ComponentProps<typeof TeamAccessMenu>, "disabled" | "inForm">;

function PermissionRow({
  label,
  hint,
  children,
}: {
  label: string;
  hint: string;
  children: ReactNode;
}) {
  return (
    <div className="flex min-h-14 items-center justify-between gap-3 py-1.5">
      <div className="min-w-0">
        <p className="text-xs">{label}</p>
        <p className="text-3xs text-muted-foreground">{hint}</p>
      </div>
      <div className="shrink-0">{children}</div>
    </div>
  );
}

/** What members may do alone, and when the manager asks the user: two separate questions. */
export function TeamPanelPermissions({
  group,
  access,
  disabled = false,
  onChange,
}: {
  group: WorkspaceGroup;
  access?: TeamPanelAccess | undefined;
  disabled?: boolean;
  onChange: (patch: Partial<WorkspaceGroup>) => void;
}) {
  const gt = useGT();
  return (
    <PanelSection title={<T>Permissions</T>}>
      {access === undefined ? null : (
        <PermissionRow
          label={gt("Commands and files")}
          hint={gt("What members can do without asking")}
        >
          <TeamAccessMenu inForm {...access} disabled={disabled} />
        </PermissionRow>
      )}
      <PermissionRow label={gt("Plans")} hint={gt("When the manager checks with you")}>
        <DeputyModeMenu
          inForm
          value={plansPolicy(group)}
          onChange={(policy) => onChange(plansPatch(policy))}
          disabled={disabled}
        />
      </PermissionRow>
    </PanelSection>
  );
}

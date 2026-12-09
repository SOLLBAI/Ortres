import { T } from "gt-react";
import { CrownIcon, ShieldIcon } from "lucide-react";

import type { TeamMemberBadge } from "./types";

/** The manager/leader tag, shared by Team Overview's member rows and the sidebar sessions box. */
export function MemberRoleBadge({ badge }: { badge: TeamMemberBadge }) {
  return (
    <span className="inline-flex shrink-0 items-center gap-0.5 rounded bg-primary/10 px-1 text-4xs font-medium text-primary">
      {badge === "leader" ? (
        <CrownIcon className="size-2.5" />
      ) : (
        <ShieldIcon className="size-2.5" />
      )}
      {badge === "leader" ? <T>Team Leader</T> : <T>Manager</T>}
    </span>
  );
}

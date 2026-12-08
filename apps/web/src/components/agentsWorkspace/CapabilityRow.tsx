import { T, useGT } from "gt-react";
import { XIcon } from "lucide-react";

import { Checkbox } from "../ui/checkbox";
import type { CapabilityEntry } from "./capabilitySelection";

/**
 * One capability row: a checkbox for an available item, or an "Unavailable" row with a remove
 * control for an assignment whose marketplace item is gone, disabled, or out of scope.
 */
export function CapabilityRow({
  entry,
  onChange,
  compact = false,
}: {
  entry: CapabilityEntry;
  onChange: (checked: boolean) => void;
  compact?: boolean;
}) {
  const gt = useGT();
  const rowClass = compact
    ? "flex items-center gap-2 rounded-md px-1 py-0.5 text-2xs text-muted-foreground"
    : "flex items-center gap-2 rounded-md px-1 py-1 text-xs";
  if (entry.unavailable) {
    return (
      <div className={rowClass}>
        <span className="min-w-0 flex-1 truncate">{entry.label}</span>
        <span className="shrink-0 text-3xs text-muted-foreground">
          <T>Unavailable</T>
        </span>
        <button
          type="button"
          aria-label={gt("Remove {name}", { name: entry.label })}
          className="grid size-4 shrink-0 place-items-center rounded-full text-muted-foreground hover:bg-foreground/10 hover:text-foreground"
          onClick={() => onChange(false)}
        >
          <XIcon className="size-2.5" />
        </button>
      </div>
    );
  }
  return (
    <label className={rowClass}>
      <Checkbox checked={entry.checked} onCheckedChange={onChange} />
      <span className="min-w-0 flex-1 truncate">{entry.label}</span>
    </label>
  );
}

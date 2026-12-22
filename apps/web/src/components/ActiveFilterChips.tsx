import { T, useGT } from "gt-react";
import { XIcon } from "lucide-react";

import { Badge } from "~/components/ui/badge";
import { Button } from "~/components/ui/button";

export interface ActiveFilter {
  readonly key: string;
  readonly label: string;
  readonly remove: () => void;
}

/** Every filter narrowing the list, each with its own way off. */
export function ActiveFilterChips({
  filters,
  onClear,
}: {
  filters: ReadonlyArray<ActiveFilter>;
  onClear: () => void;
}) {
  const gt = useGT();
  if (filters.length === 0) return null;
  return (
    <div
      role="group"
      aria-label={gt("Active filters")}
      className="flex flex-wrap items-center gap-1.5"
    >
      {filters.map((filter) => (
        <Badge
          key={filter.key}
          variant="info"
          size="control"
          render={
            <button
              type="button"
              aria-label={gt("Remove filter: {filter}", { filter: filter.label })}
              onClick={filter.remove}
            />
          }
        >
          <span className="max-w-64 truncate">{filter.label}</span>
          <XIcon aria-hidden />
        </Badge>
      ))}
      {filters.length > 1 ? (
        <Button size="xs" variant="ghost-muted" onClick={onClear}>
          <T>Clear all</T>
        </Button>
      ) : null}
    </div>
  );
}

import { cn } from "~/lib/utils";

import { ROLE_COLORS } from "./types";

/** A row of the agent colors to pick from. */
export function ColorField({
  label,
  value,
  onChange,
}: {
  label: string;
  value: string;
  onChange: (color: string) => void;
}) {
  return (
    <div className="grid gap-1 sm:col-span-2">
      <span className="text-3xs font-medium uppercase tracking-widest text-muted-foreground">
        {label}
      </span>
      <div className="flex flex-wrap items-center gap-1.5">
        {ROLE_COLORS.map((color) => (
          <button
            key={color}
            type="button"
            aria-label={color}
            aria-pressed={value === color}
            className={cn(
              "size-6 rounded-full border-2 transition-transform",
              value === color ? "scale-110 border-foreground" : "border-transparent",
            )}
            style={{ backgroundColor: color }}
            onClick={() => onChange(color)}
          />
        ))}
      </div>
    </div>
  );
}

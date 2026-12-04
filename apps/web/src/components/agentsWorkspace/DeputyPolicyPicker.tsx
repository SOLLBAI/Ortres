import { useGT } from "gt-react";

import { cn } from "~/lib/utils";
import type { DeputyDecisionPolicy } from "./types";

/**
 * How much the deputy decides before asking the user. Used when creating a team and from the
 * team's members tab, where a change reaches the deputy's session on its next message.
 */
export function DeputyPolicyPicker({
  value,
  onChange,
  stacked = false,
}: {
  value: DeputyDecisionPolicy;
  onChange: (policy: DeputyDecisionPolicy) => void;
  /** One option per row, for narrow panels. */
  stacked?: boolean;
}) {
  const gt = useGT();
  const options = [
    {
      value: "decide",
      label: gt("Decide and report"),
      hint: gt("The deputy answers work questions and tells you what it chose."),
    },
    {
      value: "balanced",
      label: gt("Ask when unsure"),
      hint: gt("The deputy decides when it can and asks you otherwise."),
    },
    {
      value: "ask",
      label: gt("Ask me first"),
      hint: gt("The deputy asks you before answering questions that change the plan."),
    },
  ] as const satisfies ReadonlyArray<{
    value: DeputyDecisionPolicy;
    label: string;
    hint: string;
  }>;
  return (
    <div className={cn("grid gap-1.5", !stacked && "sm:grid-cols-3")}>
      {options.map((option) => (
        <button
          key={option.value}
          type="button"
          aria-pressed={value === option.value}
          className={cn(
            "rounded-md border border-border px-2.5 py-2 text-left transition-colors",
            value === option.value ? "border-primary/60 bg-primary/5" : "hover:bg-muted/50",
          )}
          onClick={() => onChange(option.value)}
        >
          <span className="block text-2xs font-medium">{option.label}</span>
          <span className="mt-0.5 block text-3xs leading-relaxed text-muted-foreground">
            {option.hint}
          </span>
        </button>
      ))}
    </div>
  );
}

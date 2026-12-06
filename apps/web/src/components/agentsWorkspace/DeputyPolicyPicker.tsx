import { useGT } from "gt-react";

import { cn } from "~/lib/utils";
import type { DeputyDecisionPolicy } from "./types";

/** The three deputy modes, with a short label and what each one means. */
export function useDeputyPolicyOptions() {
  const gt = useGT();
  return [
    {
      value: "decide",
      label: gt("Decide and report"),
      hint: gt("The manager answers work questions and tells you what it chose."),
    },
    {
      value: "balanced",
      label: gt("Ask when unsure"),
      hint: gt("The manager decides when it can and asks you otherwise."),
    },
    {
      value: "ask",
      label: gt("Ask me first"),
      hint: gt("The manager asks you before answering questions that change the plan."),
    },
  ] as const satisfies ReadonlyArray<{
    value: DeputyDecisionPolicy;
    label: string;
    hint: string;
  }>;
}

/** How much the deputy decides before asking the user, picked when creating a team. */
export function DeputyPolicyPicker({
  value,
  onChange,
}: {
  value: DeputyDecisionPolicy;
  onChange: (policy: DeputyDecisionPolicy) => void;
}) {
  const options = useDeputyPolicyOptions();
  return (
    <div className="grid gap-1.5 sm:grid-cols-3">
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

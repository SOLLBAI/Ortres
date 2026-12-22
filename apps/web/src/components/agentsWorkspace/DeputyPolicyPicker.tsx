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
      hint: gt(
        "The manager asks before it changes the plan. Plans and workflows wait for your OK.",
      ),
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
    <div className="grid gap-1.5">
      {options.map((option) => {
        const selected = value === option.value;
        return (
          <button
            key={option.value}
            type="button"
            aria-pressed={selected}
            className={cn(
              "flex items-start gap-2.5 rounded-lg border px-3 py-2.5 text-left transition-colors",
              selected ? "border-primary/60 bg-primary/5" : "border-border hover:bg-muted/50",
            )}
            onClick={() => onChange(option.value)}
          >
            <span
              aria-hidden
              className={cn(
                "mt-0.5 flex size-4 shrink-0 items-center justify-center rounded-full border",
                selected ? "border-primary" : "border-muted-foreground/50",
              )}
            >
              {selected ? <span className="size-2 rounded-full bg-primary" /> : null}
            </span>
            <span className="min-w-0">
              <span className="block text-xs font-medium">{option.label}</span>
              <span className="mt-0.5 block text-xs leading-relaxed text-muted-foreground">
                {option.hint}
              </span>
            </span>
          </button>
        );
      })}
    </div>
  );
}

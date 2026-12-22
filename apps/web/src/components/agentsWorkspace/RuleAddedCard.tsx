import { T } from "gt-react";
import { ListChecksIcon } from "lucide-react";

import { Button } from "../ui/button";
import type { TeamRule } from "./types";

export interface ChatTeamRules {
  readonly list: ReadonlyArray<TeamRule>;
  readonly onEdit?: (ruleId: string) => void;
  readonly onRemove?: (ruleId: string) => void;
}

/** Tells the chat a member added a rule the user asked for, with a way to change or undo it. */
export function RuleAddedCard({
  text,
  ruleId,
  rules,
}: {
  text: string;
  ruleId: string;
  rules: ChatTeamRules | undefined;
}) {
  const kept = rules?.list.some((rule) => rule.id === ruleId) ?? false;
  return (
    <div className="mx-auto flex w-fit max-w-full items-center gap-3 rounded-xl border border-border bg-card px-3 py-2 text-xs">
      <ListChecksIcon className="size-4 shrink-0 text-muted-foreground" />
      <p className="min-w-0 wrap-anywhere">{text}</p>
      {!kept ? (
        <span className="shrink-0 text-muted-foreground">
          <T>Removed</T>
        </span>
      ) : rules?.onRemove === undefined ? null : (
        <span className="flex shrink-0 gap-1">
          <Button size="xs" variant="ghost" onClick={() => rules.onEdit?.(ruleId)}>
            <T>Edit</T>
          </Button>
          <Button size="xs" variant="outline" onClick={() => rules.onRemove?.(ruleId)}>
            <T>Undo</T>
          </Button>
        </span>
      )}
    </div>
  );
}

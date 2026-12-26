import { T } from "gt-react";
import { ListChecksIcon } from "lucide-react";

import { Button } from "../ui/button";
import type { TeamRule } from "./types";

export interface ChatTeamRules {
  readonly list: ReadonlyArray<TeamRule>;
  readonly onEdit?: (ruleId: string) => void;
  readonly onRemove?: (ruleId: string) => void;
  readonly onRestore?: (rule: TeamRule) => void;
}

/** Tells the chat a member changed the team's rules, with a way to undo or edit it. */
export function RuleAddedCard({
  text,
  ruleId,
  was,
  rules,
}: {
  text: string;
  ruleId: string;
  /** What the rule said before, for a rule that was changed or removed. */
  was?: string | undefined;
  rules: ChatTeamRules | undefined;
}) {
  const current = rules?.list.find((rule) => rule.id === ruleId);
  const undone = was === undefined ? current === undefined : current?.text === was;
  const undo =
    was === undefined
      ? rules?.onRemove && (() => rules.onRemove?.(ruleId))
      : rules?.onRestore && (() => rules.onRestore?.({ id: ruleId, text: was }));
  return (
    <div className="mx-auto flex w-fit max-w-full items-center gap-3 rounded-xl border border-border bg-card px-3 py-2 text-xs">
      <ListChecksIcon className="size-4 shrink-0 text-muted-foreground" />
      <p className="min-w-0 wrap-anywhere">{text}</p>
      {undone ? (
        <span className="shrink-0 text-muted-foreground">
          {was === undefined ? <T>Removed</T> : <T>Undone</T>}
        </span>
      ) : undo === undefined ? null : (
        <span className="flex shrink-0 gap-1">
          {current === undefined ? null : (
            <Button size="xs" variant="ghost" onClick={() => rules?.onEdit?.(ruleId)}>
              <T>Edit</T>
            </Button>
          )}
          <Button size="xs" variant="outline" onClick={undo}>
            <T>Undo</T>
          </Button>
        </span>
      )}
    </div>
  );
}

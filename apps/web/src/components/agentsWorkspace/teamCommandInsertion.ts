import { extendReplacementRangeForTrailingSpace, type ComposerTrigger } from "../../composer-logic";
import type { ComposerCommandItem } from "../chat/ComposerCommandMenu";

/** What `/`, provider commands and skills insert into the team draft. */
export function teamCommandReplacement(
  item: Extract<
    ComposerCommandItem,
    { type: "slash-command" | "provider-slash-command" | "skill" }
  >,
): string {
  if (item.type === "slash-command") return `/${item.command} `;
  if (item.type === "provider-slash-command") return `/${item.command.name} `;
  return `$${item.skill.name} `;
}

/** Replaces the active `/` token with the picked command and returns the new caret. */
export function insertTeamCommand(
  draft: string,
  trigger: ComposerTrigger,
  item: Parameters<typeof teamCommandReplacement>[0],
): { readonly text: string; readonly caret: number } {
  const replacement = teamCommandReplacement(item);
  const replacedTo = extendReplacementRangeForTrailingSpace(draft, trigger.rangeEnd, replacement);
  return {
    text: `${draft.slice(0, trigger.rangeStart)}${replacement}${draft.slice(replacedTo)}`,
    caret: trigger.rangeStart + replacement.length,
  };
}

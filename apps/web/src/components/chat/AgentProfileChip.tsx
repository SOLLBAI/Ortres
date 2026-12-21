import type { AgentProfileId, EnvironmentId } from "@ortres/contracts";
import { useGT } from "gt-react";
import { BotIcon } from "lucide-react";

import { cn } from "~/lib/utils";
import { Tooltip, TooltipPopup, TooltipTrigger } from "../ui/tooltip";
import { resolveAgentProfileHint } from "./agentProfiles.logic";
import { useAgentProfiles } from "./useAgentProfiles";

/** A thread's fixed agent profile. A profile deleted since shows as a deleted agent, muted. */
export function AgentProfileChip(props: {
  environmentId: EnvironmentId;
  profileId: AgentProfileId;
  className?: string;
  /** Rows that already sit in a hover target skip their own tooltip. */
  tooltip?: boolean;
}) {
  const gt = useGT();
  const hint = resolveAgentProfileHint(props.profileId, useAgentProfiles(props.environmentId));
  if (hint === null) return null;
  const missing = hint.kind === "missing";
  const name = missing ? gt("Deleted agent") : hint.profile.name;
  const icon = missing ? undefined : hint.profile.icon;
  const description = missing
    ? gt("Its sessions stay; new messages run without its instructions.")
    : hint.profile.description?.trim() || null;
  const chip = (
    <span
      className={cn(
        "inline-flex min-w-0 shrink-0 items-center gap-1 text-secondary-label",
        missing && "opacity-60",
        props.className,
      )}
    >
      {icon ? (
        <span aria-hidden className="shrink-0 leading-none">
          {icon}
        </span>
      ) : (
        <BotIcon aria-hidden className="size-3 shrink-0 opacity-60" />
      )}
      <span className="max-w-24 truncate">{name}</span>
    </span>
  );
  if (props.tooltip === false) return chip;
  return (
    <Tooltip>
      <TooltipTrigger render={chip} />
      <TooltipPopup side="top">
        {gt("Agent profile: {name}", { name })}
        {description ? <div className="text-muted-foreground">{description}</div> : null}
      </TooltipPopup>
    </Tooltip>
  );
}

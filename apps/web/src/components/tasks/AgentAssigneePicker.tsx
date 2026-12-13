import { T, useGT } from "gt-react";
import { CheckIcon, ChevronsUpDownIcon, PencilLineIcon } from "lucide-react";
import { useState } from "react";

import { Button } from "../ui/button";
import {
  Combobox,
  ComboboxEmpty,
  ComboboxItem,
  ComboboxList,
  ComboboxPopup,
  ComboboxSearchInput,
  ComboboxTrigger,
} from "../ui/combobox";
import { Input } from "../ui/input";
import type { AssignableAgent } from "./useProjectAssignableAgents";

const UNASSIGNED = "__ortres-task-unassigned__";

/**
 * Picks who a task is for from the project's agents and team members. Free text stays available
 * behind an explicit "custom label" action, because a label matching no agent links to nobody.
 */
export function AgentAssigneePicker({
  agents,
  value,
  onChange,
  ariaLabel,
}: {
  agents: ReadonlyArray<AssignableAgent>;
  value: string;
  onChange: (value: string) => void;
  /** Accessible name for the trigger and the custom label field. */
  ariaLabel: string;
}) {
  const gt = useGT();
  const [query, setQuery] = useState("");
  const [custom, setCustom] = useState(false);

  if (custom) {
    return (
      <div className="grid min-w-0 gap-1">
        <Input
          aria-label={ariaLabel}
          placeholder={gt("Custom agent label")}
          value={value}
          onValueChange={onChange}
        />
        <button
          type="button"
          className="justify-self-start text-3xs text-muted-foreground hover:text-foreground"
          onClick={() => setCustom(false)}
        >
          <T>Choose from project agents</T>
        </button>
      </div>
    );
  }

  const needle = query.trim().toLowerCase();
  const visibleAgents = agents.filter((agent) =>
    [agent.name, agent.role, agent.teamName ?? ""].join(" ").toLowerCase().includes(needle),
  );
  const showUnassigned = needle.length === 0 || "unassigned".startsWith(needle);
  const items = [...(showUnassigned ? [UNASSIGNED] : []), ...visibleAgents.map((a) => a.name)];
  const byName = new Map(agents.map((agent) => [agent.name, agent]));

  return (
    <Combobox
      items={items}
      filteredItems={items}
      autoHighlight
      itemToStringLabel={(item: string) => (item === UNASSIGNED ? gt("Unassigned") : item)}
      value={value.length === 0 ? UNASSIGNED : value}
      onOpenChange={(open) => {
        if (!open) setQuery("");
      }}
      onValueChange={(next) => {
        if (next === null) return;
        onChange(next === UNASSIGNED ? "" : next);
      }}
    >
      <ComboboxTrigger
        render={
          <Button
            type="button"
            variant="outline"
            size="sm"
            className="w-full min-w-0 justify-between [contain:inline-size]"
            aria-label={ariaLabel}
          />
        }
      >
        <span className="min-w-0 truncate">
          {value.length === 0 ? (
            <span className="text-muted-foreground">{gt("Unassigned")}</span>
          ) : (
            value
          )}
        </span>
        <ChevronsUpDownIcon className="opacity-60" />
      </ComboboxTrigger>
      <ComboboxPopup align="start">
        <ComboboxSearchInput
          aria-label={gt("Search agents")}
          placeholder={gt("Search agents")}
          value={query}
          onChange={(event) => setQuery(event.target.value)}
        />
        <ComboboxEmpty>
          <T>No agents match your search.</T>
        </ComboboxEmpty>
        <ComboboxList>
          {(item: string) => {
            if (item === UNASSIGNED) {
              return (
                <ComboboxItem key={item} value={item}>
                  <span className="min-w-0 flex-1 truncate text-muted-foreground">
                    {gt("Unassigned")}
                  </span>
                  {value.length === 0 ? <CheckIcon className="ml-auto" /> : null}
                </ComboboxItem>
              );
            }
            const agent = byName.get(item);
            return (
              <ComboboxItem key={item} value={item}>
                <span className="min-w-0 flex-1">
                  <span className="block truncate">{item}</span>
                  {agent === undefined ? null : (
                    <span className="block truncate text-3xs text-muted-foreground">
                      {[agent.role, agent.teamName]
                        .filter((part): part is string => part !== null && part !== "")
                        .join(" · ")}
                    </span>
                  )}
                </span>
                {item === value ? <CheckIcon className="ml-auto" /> : null}
              </ComboboxItem>
            );
          }}
        </ComboboxList>
        <div className="border-t border-border/70 p-1">
          <button
            type="button"
            className="flex w-full items-center gap-1.5 rounded-sm px-2 py-1.5 text-start text-3xs text-muted-foreground hover:bg-foreground/[0.06] hover:text-foreground"
            onClick={() => {
              setCustom(true);
              setQuery("");
            }}
          >
            <PencilLineIcon className="size-3" />
            <T>Use a custom label</T>
          </button>
        </div>
      </ComboboxPopup>
    </Combobox>
  );
}

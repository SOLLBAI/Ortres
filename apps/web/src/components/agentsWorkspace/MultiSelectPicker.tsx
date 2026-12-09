import { T, useGT } from "gt-react";
import { CheckIcon, ChevronsUpDownIcon, XIcon } from "lucide-react";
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

export interface MultiSelectOption {
  readonly id: string;
  readonly label: string;
  /** An assignment whose marketplace item is gone, disabled, or out of scope. */
  readonly unavailable?: boolean;
}

/**
 * Searchable multi-select for an agent's capability lists: chips for what is selected (each
 * removable), a trigger that opens a list with search. Ids are the stored values and labels are
 * what the user sees; ids without an option fall back to the id so older saved values still show.
 */
export function MultiSelectPicker({
  options,
  selected,
  onChange,
  placeholder,
  triggerLabel,
}: {
  options: ReadonlyArray<MultiSelectOption>;
  selected: ReadonlyArray<string>;
  onChange: (next: ReadonlyArray<string>) => void;
  placeholder?: string;
  /** Accessible name for the trigger, e.g. "Skills". */
  triggerLabel: string;
}) {
  const gt = useGT();
  const [query, setQuery] = useState("");
  const needle = query.trim().toLowerCase();
  const labelFor = (id: string) => options.find((option) => option.id === id)?.label ?? id;
  const isUnavailable = (id: string) =>
    options.find((option) => option.id === id)?.unavailable === true;
  const items = options.map((option) => option.id);
  const selectedSet = new Set(selected);
  const filteredItems = needle
    ? items.filter(
        (id) => id.toLowerCase().includes(needle) || labelFor(id).toLowerCase().includes(needle),
      )
    : items;

  return (
    <div className="grid min-w-0 gap-1.5">
      {selected.length === 0 ? null : (
        <div className="flex min-w-0 flex-wrap gap-1">
          {selected.map((id) => (
            <span
              key={id}
              className="inline-flex min-w-0 max-w-full items-center gap-1 rounded-full border border-border bg-muted/60 py-0.5 ps-2 pe-1 text-3xs text-foreground"
            >
              <span className="min-w-0 truncate">{labelFor(id)}</span>
              {isUnavailable(id) ? (
                <span className="shrink-0 text-muted-foreground">
                  <T>Unavailable</T>
                </span>
              ) : null}
              <button
                type="button"
                aria-label={gt("Remove {name}", { name: labelFor(id) })}
                className="grid size-4 shrink-0 place-items-center rounded-full text-muted-foreground hover:bg-foreground/10 hover:text-foreground"
                onClick={() => onChange(selected.filter((entry) => entry !== id))}
              >
                <XIcon className="size-2.5" />
              </button>
            </span>
          ))}
        </div>
      )}
      <Combobox
        multiple
        items={items}
        filteredItems={filteredItems}
        value={[...selected]}
        onValueChange={(next) => onChange(next)}
        onOpenChange={(open) => {
          if (!open) setQuery("");
        }}
      >
        <ComboboxTrigger
          render={
            <Button
              type="button"
              variant="outline"
              size="compact"
              className="w-full min-w-0 justify-between"
              aria-label={triggerLabel}
            />
          }
        >
          <span className="min-w-0 truncate text-muted-foreground">
            {placeholder ?? gt("Select…")}
          </span>
          <ChevronsUpDownIcon className="opacity-60" />
        </ComboboxTrigger>
        <ComboboxPopup align="start">
          <ComboboxSearchInput
            aria-label={gt("Search options")}
            placeholder={gt("Search options")}
            value={query}
            onChange={(event) => setQuery(event.target.value)}
          />
          <ComboboxEmpty>
            <T>No matching options.</T>
          </ComboboxEmpty>
          <ComboboxList>
            {(id: string) => (
              <ComboboxItem key={id} value={id}>
                <span className="min-w-0 flex-1 truncate">{labelFor(id)}</span>
                {isUnavailable(id) ? (
                  <span className="shrink-0 text-3xs text-muted-foreground">
                    <T>Unavailable</T>
                  </span>
                ) : null}
                {selectedSet.has(id) ? <CheckIcon className="ml-auto" /> : null}
              </ComboboxItem>
            )}
          </ComboboxList>
        </ComboboxPopup>
      </Combobox>
    </div>
  );
}

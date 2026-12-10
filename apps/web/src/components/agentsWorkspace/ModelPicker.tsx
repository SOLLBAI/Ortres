import { T, useGT } from "gt-react";
import { CheckIcon, ChevronsUpDownIcon } from "lucide-react";
import { useState } from "react";

import { ComposerControl } from "../chat/ComposerControl";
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
import { modelOptionLabel, modelOptionTriggerLabel } from "./agentModelLabels";
import type { AgentModelOption } from "./agentForm";

/**
 * Model dropdown with search. A plain Select aligns its list to the trigger and keeps growing as
 * the list scrolls; a combobox has a fixed-height popup and filters long model lists quickly.
 * `formatLabel` gives a model slug its friendly name (the value stays the slug), and `disabled`
 * keeps the trigger read-only, e.g. while the agent behind it is working.
 */
export function ModelPicker({
  models,
  value,
  onChange,
  placeholder,
  formatLabel,
  disabled = false,
  ariaLabel,
  variant = "form",
}: {
  models: ReadonlyArray<AgentModelOption | string>;
  value: string;
  onChange: (model: string) => void;
  placeholder?: string;
  /** Friendly label for a model slug; defaults to the model's own label. */
  formatLabel?: (model: string) => string;
  disabled?: boolean;
  /** Accessible name for the trigger; it has no visible input of its own. */
  ariaLabel?: string;
  /** "composer" draws the trigger like the chat composer's model chip instead of a form field. */
  variant?: "form" | "composer";
}) {
  const gt = useGT();
  const [query, setQuery] = useState("");
  const needle = query.trim().toLowerCase();
  const items: ReadonlyArray<AgentModelOption> = models.map((model) =>
    typeof model === "string" ? { slug: model, name: model } : model,
  );
  const label = (model: AgentModelOption) =>
    formatLabel === undefined ? modelOptionTriggerLabel(model) : formatLabel(model.slug);
  const filteredItems = needle
    ? items.filter((model) => {
        const text = `${model.slug} ${model.name} ${modelOptionLabel(model)} ${label(model)}`;
        return text.toLowerCase().includes(needle);
      })
    : items;
  const selected = items.find((model) => model.slug === value) ?? null;

  return (
    <Combobox
      items={items}
      filteredItems={filteredItems}
      autoHighlight
      itemToStringLabel={label}
      value={selected}
      onOpenChange={(open) => {
        if (!open) setQuery("");
      }}
      onValueChange={(model) => {
        if (model && !disabled) onChange(model.slug);
      }}
    >
      <ComboboxTrigger
        render={
          variant === "composer" ? (
            <ComposerControl
              className="max-w-64 min-w-0 pe-1"
              disabled={disabled || models.length === 0}
              aria-label={ariaLabel}
            />
          ) : (
            <Button
              type="button"
              variant="outline"
              size="sm"
              // A long model name truncates instead of widening the form column it sits in.
              className="w-full min-w-0 justify-between [contain:inline-size]"
              disabled={disabled || models.length === 0}
              aria-label={ariaLabel}
            />
          )
        }
      >
        <span className="min-w-0 truncate" data-composer-control-label>
          {selected ? label(selected) : (placeholder ?? gt("Default model"))}
        </span>
        {variant === "composer" ? null : <ChevronsUpDownIcon className="opacity-60" />}
      </ComboboxTrigger>
      <ComboboxPopup align="start">
        <ComboboxSearchInput
          aria-label={gt("Search models")}
          placeholder={gt("Search models")}
          value={query}
          onChange={(event) => setQuery(event.target.value)}
        />
        <ComboboxEmpty>
          <T>No matching models.</T>
        </ComboboxEmpty>
        <ComboboxList>
          {(model: AgentModelOption) => (
            <ComboboxItem key={model.slug} value={model}>
              <span
                className="min-w-0 flex-1 line-clamp-2 wrap-anywhere"
                onPointerEnter={(event) => {
                  const display = event.currentTarget;
                  display.title =
                    display.scrollWidth > display.clientWidth ||
                    display.scrollHeight > display.clientHeight
                      ? model.slug
                      : "";
                }}
              >
                {label(model)}
              </span>
              {model.slug === value ? <CheckIcon className="ml-auto" /> : null}
            </ComboboxItem>
          )}
        </ComboboxList>
      </ComboboxPopup>
    </Combobox>
  );
}

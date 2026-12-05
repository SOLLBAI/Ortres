import { formatModelSlugName } from "@t3tools/shared/model";
import { T, useGT } from "gt-react";
import { CheckIcon, ChevronsUpDownIcon } from "lucide-react";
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
import type { AgentModelOption } from "./agentForm";
import {
  modelOptionLabel,
  modelOptionSearchText,
  modelOptionTriggerLabel,
} from "./agentModelLabels";

/**
 * Model dropdown with search. A plain Select aligns its list to the trigger and keeps growing as
 * the list scrolls; a combobox has a fixed-height popup and filters long model lists quickly.
 *
 * The value is the stored model slug; rows and the trigger show the friendly label, so the
 * picker matches the chat page while the agent keeps persisting the slug.
 */
export function ModelPicker({
  models,
  value,
  onChange,
  placeholder,
}: {
  models: ReadonlyArray<AgentModelOption>;
  value: string;
  onChange: (model: string) => void;
  placeholder?: string;
}) {
  const gt = useGT();
  const [query, setQuery] = useState("");
  const needle = query.trim().toLowerCase();
  const items = [...models];
  const filteredItems = needle
    ? items.filter((model) => modelOptionSearchText(model).includes(needle))
    : items;
  const selected = items.find((model) => model.slug === value);
  const triggerLabel =
    selected === undefined
      ? value.length > 0
        ? formatModelSlugName(value)
        : ""
      : modelOptionTriggerLabel(selected);

  return (
    <Combobox
      items={items}
      filteredItems={filteredItems}
      autoHighlight
      itemToStringLabel={(model) => modelOptionTriggerLabel(model)}
      itemToStringValue={(model) => model.slug}
      isItemEqualToValue={(a, b) => a.slug === b.slug}
      value={selected ?? null}
      onOpenChange={(open) => {
        if (!open) setQuery("");
      }}
      onValueChange={(model) => {
        const picked = model as AgentModelOption | string | null;
        const slug = typeof picked === "string" ? picked : picked?.slug;
        if (slug) onChange(slug);
      }}
    >
      <ComboboxTrigger
        render={
          <Button
            type="button"
            variant="outline"
            size="sm"
            className="w-full justify-between"
            disabled={models.length === 0}
          />
        }
      >
        <span className="min-w-0 truncate">
          {triggerLabel || placeholder || gt("Default model")}
        </span>
        <ChevronsUpDownIcon className="opacity-60" />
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
          {(model: AgentModelOption) => {
            const label = modelOptionLabel(model);
            return (
              <ComboboxItem key={model.slug} value={model.slug}>
                <span
                  className="min-w-0 flex-1 line-clamp-2 wrap-anywhere"
                  onPointerEnter={(event) => {
                    const element = event.currentTarget;
                    element.title =
                      element.scrollWidth > element.clientWidth ||
                      element.scrollHeight > element.clientHeight
                        ? label
                        : "";
                  }}
                >
                  {label}
                </span>
                {model.slug === value ? <CheckIcon className="ml-auto" /> : null}
              </ComboboxItem>
            );
          }}
        </ComboboxList>
      </ComboboxPopup>
    </Combobox>
  );
}

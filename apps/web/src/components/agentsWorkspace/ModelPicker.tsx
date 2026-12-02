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

/**
 * Model dropdown with search. A plain Select aligns its list to the trigger and keeps growing as
 * the list scrolls; a combobox has a fixed-height popup and filters long model lists quickly.
 */
export function ModelPicker({
  models,
  value,
  onChange,
  placeholder,
}: {
  models: ReadonlyArray<string>;
  value: string;
  onChange: (model: string) => void;
  placeholder?: string;
}) {
  const gt = useGT();
  const [query, setQuery] = useState("");
  const needle = query.trim().toLowerCase();
  const items = [...models];
  const filteredItems = needle
    ? items.filter((model) => model.toLowerCase().includes(needle))
    : items;

  return (
    <Combobox
      items={items}
      filteredItems={filteredItems}
      autoHighlight
      itemToStringLabel={(model) => model}
      value={value || null}
      onOpenChange={(open) => {
        if (!open) setQuery("");
      }}
      onValueChange={(model) => {
        if (model) onChange(model);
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
        <span className="min-w-0 truncate">{value || placeholder || gt("Default model")}</span>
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
          {(model: string) => (
            <ComboboxItem key={model} value={model}>
              <span
                className="min-w-0 flex-1 line-clamp-2 wrap-anywhere"
                onPointerEnter={(event) => {
                  const label = event.currentTarget;
                  label.title =
                    label.scrollWidth > label.clientWidth || label.scrollHeight > label.clientHeight
                      ? model
                      : "";
                }}
              >
                {model}
              </span>
              {model === value ? <CheckIcon className="ml-auto" /> : null}
            </ComboboxItem>
          )}
        </ComboboxList>
      </ComboboxPopup>
    </Combobox>
  );
}

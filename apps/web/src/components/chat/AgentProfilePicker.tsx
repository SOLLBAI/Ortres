import type {
  AgentProfile,
  EnvironmentId,
  ProviderDriverKind,
  RuntimeMode,
} from "@t3tools/contracts";
import { useGT } from "gt-react";

import type { ProviderInstanceEntry } from "../../providerInstances";
import { BotIcon, ChevronDownIcon, TriangleAlertIcon } from "lucide-react";

import { type DraftId, useComposerDraftStore } from "../../composerDraftStore";
import {
  Menu,
  MenuPopup,
  MenuRadioGroup,
  MenuRadioItem,
  MenuRadioItemIndicator,
  MenuTrigger,
} from "../ui/menu";
import { Tooltip, TooltipPopup, TooltipTrigger } from "../ui/tooltip";
import {
  agentProfilePrefill,
  providerIgnoresAgentProfileInstructions,
  selectableAgentProfiles,
} from "./agentProfiles.logic";
import { ComposerControl, ComposerControlIcon } from "./ComposerControl";
import { useComposerMenuProps } from "./composerEventScope";
import { useAgentProfiles } from "./useAgentProfiles";
import { useComposerMenuState } from "./useComposerMenuState";

const NO_PROFILE = "";

function ProfileLabel(props: { profile: AgentProfile }) {
  return (
    <span className="flex min-w-0 items-center gap-2">
      <span aria-hidden className="w-4 shrink-0 text-center leading-none">
        {props.profile.icon ?? <BotIcon className="mx-auto size-3.5 text-muted-foreground" />}
      </span>
      <span className="flex min-w-0 flex-col">
        <span className="truncate">{props.profile.name}</span>
        {props.profile.description ? (
          <span className="line-clamp-2 text-muted-foreground text-xs">
            {props.profile.description}
          </span>
        ) : null}
      </span>
    </span>
  );
}

/** Starts a draft thread as an agent profile; the choice is fixed once the thread exists. */
export function AgentProfilePicker(props: {
  environmentId: EnvironmentId;
  draftId: DraftId;
  selectedProvider: ProviderDriverKind;
  instanceEntries: ReadonlyArray<ProviderInstanceEntry>;
  size: "sm" | "xs";
  hidden: boolean;
  onRuntimeModeChange: (mode: RuntimeMode) => void;
}) {
  const gt = useGT();
  const composerFloatingLayerProps = useComposerMenuProps();
  const [open, setOpen] = useComposerMenuState(props.hidden);
  const profiles = useAgentProfiles(props.environmentId);
  const selectedId = useComposerDraftStore(
    (store) => store.draftThreadsByThreadKey[props.draftId]?.agentProfileId,
  );
  const selectable = selectableAgentProfiles(profiles);
  if (selectable.length === 0 && selectedId === undefined) return null;

  const selected =
    selectedId === undefined ? undefined : profiles?.find((p) => p.id === selectedId);
  const ignored =
    selected !== undefined && providerIgnoresAgentProfileInstructions(props.selectedProvider);
  const ignoredNote = gt("This provider ignores agent profile instructions.");
  const label = selected?.name ?? selectedId ?? gt("No profile");

  const choose = (value: string) => {
    const profile = selectable.find((candidate) => candidate.id === value);
    const store = useComposerDraftStore.getState();
    const prefill = profile ? agentProfilePrefill(profile) : {};
    store.setDraftThreadContext(props.draftId, {
      agentProfileId: profile ? profile.id : null,
      ...(prefill.interactionMode ? { interactionMode: prefill.interactionMode } : {}),
    });
    if (prefill.interactionMode) store.setInteractionMode(props.draftId, prefill.interactionMode);
    if (
      prefill.modelSelection &&
      props.instanceEntries.some((entry) => entry.instanceId === prefill.modelSelection?.instanceId)
    ) {
      store.setModelSelection(props.draftId, prefill.modelSelection, {
        explicit: true,
        replaceOptions: true,
      });
    }
    if (prefill.runtimeMode) props.onRuntimeModeChange(prefill.runtimeMode);
  };

  return (
    <Menu open={open} onOpenChange={setOpen}>
      <Tooltip>
        <TooltipTrigger
          render={
            <MenuTrigger
              render={
                <ComposerControl
                  size={props.size}
                  className="max-w-40 shrink-0"
                  aria-label={gt("Agent profile: {name}", { name: label })}
                />
              }
            />
          }
        >
          {selected?.icon ? (
            <span aria-hidden className="shrink-0 leading-none">
              {selected.icon}
            </span>
          ) : (
            <ComposerControlIcon icon={BotIcon} size={props.size} />
          )}
          {selectedId === undefined ? null : <span className="min-w-0 truncate">{label}</span>}
          {ignored ? <TriangleAlertIcon aria-hidden className="size-3.5 text-warning" /> : null}
          <ChevronDownIcon
            aria-hidden
            data-composer-control-chevron
            className="size-3 opacity-60"
          />
        </TooltipTrigger>
        <TooltipPopup side="top">{ignored ? ignoredNote : gt("Agent profile")}</TooltipPopup>
      </Tooltip>
      <MenuPopup align="start" {...composerFloatingLayerProps}>
        <MenuRadioGroup
          aria-label={gt("Agent profile")}
          value={selectedId ?? NO_PROFILE}
          onValueChange={(next: string) => choose(next)}
        >
          <MenuRadioItem value={NO_PROFILE} closeOnClick>
            <span className="flex items-center gap-3">
              <span className="flex-1">{gt("No profile")}</span>
              <MenuRadioItemIndicator />
            </span>
          </MenuRadioItem>
          {selectable.map((profile) => (
            <MenuRadioItem key={profile.id} value={profile.id} closeOnClick>
              <span className="flex items-center gap-3">
                <span className="min-w-0 flex-1">
                  <ProfileLabel profile={profile} />
                </span>
                <MenuRadioItemIndicator />
              </span>
            </MenuRadioItem>
          ))}
        </MenuRadioGroup>
        {ignored ? (
          <p className="px-2 py-1.5 text-muted-foreground text-xs">{ignoredNote}</p>
        ) : null}
      </MenuPopup>
    </Menu>
  );
}

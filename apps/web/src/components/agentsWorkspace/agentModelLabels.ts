import { formatModelSlugName } from "@ortres/shared/model";

import { getDisplayModelName, getTriggerDisplayModelName } from "../chat/providerIconUtils";
import type { AgentModelOption, ProviderOption } from "./agentForm";
import type { WorkspaceAgent } from "./types";

/**
 * The harness name to show, matching the standalone agent row: the provider's own label
 * ("Cline"). Older agents stored a generic `harness` ("ACP") that must not leak into team rows.
 */
export function agentHarnessLabel(
  agent: Pick<WorkspaceAgent, "providerLabel" | "harness">,
): string {
  return agent.providerLabel.trim() || agent.harness.trim();
}

/** The label a model row shows; the agent still stores `slug`. */
export function modelOptionLabel(model: AgentModelOption): string {
  return getDisplayModelName(model);
}

/** The label the picker trigger shows, preferring the short name like the chat composer. */
export function modelOptionTriggerLabel(model: AgentModelOption): string {
  return getTriggerDisplayModelName(model, null);
}

/** Everything a model can be searched by, so `tokenrouter` and `deepseek` both match. */
export function modelOptionSearchText(model: AgentModelOption): string {
  return [
    modelOptionLabel(model),
    model.slug,
    model.name,
    model.shortName,
    model.subProvider,
    ...(model.aliases ?? []),
  ]
    .filter((value): value is string => typeof value === "string" && value.length > 0)
    .join(" ")
    .toLowerCase();
}

function findProviderOption(
  providerOptions: ReadonlyArray<ProviderOption>,
  providerInstanceId: string | null | undefined,
): ProviderOption | undefined {
  if (providerInstanceId === null || providerInstanceId === undefined) return undefined;
  return providerOptions.find((option) => option.id === providerInstanceId);
}

/** The provider an agent runs on, for its logo; unknown instances fall back to none. */
export function providerOptionFor(
  providerOptions: ReadonlyArray<ProviderOption>,
  providerInstanceId: string | null | undefined,
): ProviderOption | undefined {
  return findProviderOption(providerOptions, providerInstanceId);
}

function findModelOption(
  providerOptions: ReadonlyArray<ProviderOption>,
  providerInstanceId: string | null | undefined,
  slug: string | null | undefined,
): AgentModelOption | undefined {
  if (slug === null || slug === undefined || slug.length === 0) return undefined;
  return findProviderOption(providerOptions, providerInstanceId)?.models.find(
    (model) => model.slug === slug,
  );
}

/**
 * A friendly label for any stored model slug. An agent may outlive a model's catalog entry, so
 * an unknown slug falls back to the chat page's formatted name instead of rendering blank.
 */
export function modelLabelForSlug(
  providerOptions: ReadonlyArray<ProviderOption>,
  providerInstanceId: string | null | undefined,
  slug: string | null | undefined,
): string {
  if (slug === null || slug === undefined || slug.length === 0) return "";
  const model = findModelOption(providerOptions, providerInstanceId, slug);
  return model === undefined ? formatModelSlugName(slug) : modelOptionLabel(model);
}

/** The label the model picker's trigger shows for a stored slug, so a summary line matches it. */
export function modelTriggerLabelForSlug(
  providerOptions: ReadonlyArray<ProviderOption>,
  providerInstanceId: string | null | undefined,
  slug: string | null | undefined,
): string {
  if (slug === null || slug === undefined || slug.length === 0) return "";
  const model = findModelOption(providerOptions, providerInstanceId, slug);
  return model === undefined ? formatModelSlugName(slug) : modelOptionTriggerLabel(model);
}

// @effect-diagnostics-next-line nodeBuiltinImport:off -- A synchronous digest inside the pure provider mapping.
import * as NodeCrypto from "node:crypto";

import {
  ProviderSetupError,
  type ServerProvider,
  type ServerSettings,
  type WsServerRefreshProvidersRpc,
} from "@ortres/contracts";
import type * as SecretResolver from "@ortres/secret-provider-core/server/SecretResolver";
import * as Effect from "effect/Effect";
import type { Rpc } from "effect/rpc";

import { invalidateSettingsSecrets } from "../sourceControl/sourceControlHostSecrets.ts";
import type * as ProviderInstanceRegistry from "./ProviderInstanceRegistry.ts";
import type * as ProviderRegistry from "./ProviderRegistry.ts";

export type ProviderRefreshInput = Rpc.Payload<typeof WsServerRefreshProvidersRpc>;

export interface ProviderRefreshServices<E> {
  readonly registry: ProviderRegistry.ProviderRegistry["Service"];
  readonly instances: ProviderInstanceRegistry.ProviderInstanceRegistry["Service"];
  readonly secrets: SecretResolver.SecretResolver["Service"];
  readonly settings: Effect.Effect<ServerSettings, E>;
  readonly workspaceScanDirectory: (cwd: string) => Effect.Effect<string>;
}

/** What a refresh forgets before the usage limits and then the providers are read again. */
export const prepareProviderRefresh = Effect.fnUntraced(function* <E>(
  { registry, secrets, settings }: ProviderRefreshServices<E>,
  input: ProviderRefreshInput,
) {
  if (input.modelCatalogOnly === true) return yield* registry.refreshModelCatalog;
  if (input.refreshModels) {
    yield* registry.invalidateModelCaches({
      instanceId: input.instanceId,
      cwd: input.cwd,
      fresh: input.fresh,
    });
  }
  if (input.reloadSecrets === true && input.instanceId === undefined) {
    yield* invalidateSettingsSecrets(secrets, settings);
  }
});

export const runProviderRefresh = Effect.fnUntraced(function* <E>(
  { registry, instances, workspaceScanDirectory }: ProviderRefreshServices<E>,
  input: ProviderRefreshInput,
) {
  let providers = yield* input.cwd !== undefined && input.instanceId !== undefined
    ? registry.refreshWorkspaceSnapshot({
        instanceId: input.instanceId,
        cwd: input.cwd,
        scanCwd: yield* workspaceScanDirectory(input.cwd),
        fresh: input.fresh === true,
      })
    : input.reloadSecrets === true
      ? registry.reloadSecretsAndRefresh(input.instanceId)
      : input.instanceId !== undefined
        ? registry.refreshInstance(input.instanceId)
        : registry.refresh();
  if (!input.refreshModels) return providers;
  for (const instance of yield* instances.listInstances) {
    if (
      !instance.refreshModels ||
      (input.instanceId !== undefined && input.instanceId !== instance.instanceId) ||
      !providers.some(
        (provider) =>
          provider.instanceId === instance.instanceId && provider.enabled && provider.installed,
      )
    )
      continue;
    yield* instance.refreshModels().pipe(
      Effect.mapError(
        (error) =>
          new ProviderSetupError({
            instanceId: instance.instanceId,
            operation: "refresh-models",
            detail: error.detail,
          }),
      ),
    );
    providers = yield* registry.refreshInstance(instance.instanceId);
  }
  return providers;
});

// Stable across restarts, so a client's cached lists stay current until the catalog changes.
// It covers the full entries: a changed description or input hint must reach the client too.
export const machineCatalogDigest = (provider: Pick<ServerProvider, "slashCommands" | "skills">) =>
  NodeCrypto.createHash("sha256")
    .update(JSON.stringify([provider.slashCommands, provider.skills]))
    .digest("hex")
    .slice(0, 16);

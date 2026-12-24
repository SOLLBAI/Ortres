import { legacyEnvName } from "@ortres/shared/ortresEnv";
import * as ConfigProvider from "effect/ConfigProvider";

/**
 * What ortresd tells this server alone. The secret opens ortresd's internal socket and marks a
 * request to this server as forwarded, so no child process may inherit it.
 */
const SIDECAR_VARIABLES = ["ORTRES_SIDECAR_SECRET", "ORTRES_ORTRESD_URL"];

/** Removes them from `env`, under both names, and returns what it removed. */
export const takeSidecarEnv = (env: NodeJS.ProcessEnv): Record<string, string> => {
  const taken: Record<string, string> = {};
  for (const name of SIDECAR_VARIABLES) {
    const value = env[name];
    if (value !== undefined) taken[name] = value;
    delete env[name];
    delete env[legacyEnvName(name)];
  }
  return taken;
};

/** Lets `Config` keep reading the variables `takeSidecarEnv` removed. */
export const layerSidecarEnv = (taken: Record<string, string>) =>
  ConfigProvider.layerAdd(ConfigProvider.fromEnv({ env: taken }), { asPrimary: true });

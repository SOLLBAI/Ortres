import type { EnvironmentId } from "@ortres/contracts";
import { createSourceControlEnvironmentAtoms } from "@ortres/client-runtime/state/source-control";
import { stableStringify } from "@ortres/shared/relaySigning";
import { Atom } from "effect/reactivity";

import { connectionAtomRuntime } from "../connection/runtime";
import { serverEnvironment } from "./server";

/** Re-checks the account when its settings change; the app never polls the forge. */
function sourceControlSettingsSignal(environmentId: EnvironmentId) {
  return Atom.make((get) =>
    stableStringify(get(serverEnvironment.settingsValueAtom(environmentId))?.sourceControlHosts),
  ).pipe(Atom.withLabel(`mobile-source-control-settings:${environmentId}`));
}

export const sourceControlEnvironment = createSourceControlEnvironmentAtoms(connectionAtomRuntime, {
  discoveryRefreshTrigger: ({ environmentId }) => sourceControlSettingsSignal(environmentId),
});

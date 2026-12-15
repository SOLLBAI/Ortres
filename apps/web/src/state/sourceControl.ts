import type { EnvironmentId } from "@ortres/contracts";
import { createSourceControlEnvironmentAtoms } from "@ortres/client-runtime/state/source-control";
import { stableStringify } from "@ortres/shared/relaySigning";
import { Atom } from "effect/reactivity";

import { connectionAtomRuntime } from "../connection/runtime";
import { serverEnvironment } from "./server";

/**
 * A signal that changes only when the account settings do, so a mounted view re-checks them
 * without polling. Snapshots rebuild mappings in other orders, so it compares sorted keys.
 */
function sourceControlSettingsSignal(environmentId: EnvironmentId) {
  return Atom.make((get) =>
    stableStringify(get(serverEnvironment.settingsValueAtom(environmentId))?.sourceControlHosts),
  ).pipe(Atom.withLabel(`web-source-control-settings:${environmentId}`));
}

export const sourceControlEnvironment = createSourceControlEnvironmentAtoms(connectionAtomRuntime, {
  discoveryRefreshTrigger: ({ environmentId }) => sourceControlSettingsSignal(environmentId),
});

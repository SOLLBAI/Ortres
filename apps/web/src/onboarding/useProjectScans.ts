import { RegistryContext, useAtomValue } from "@effect/atom-react";
import type { AgentSessionScanResult, EnvironmentId } from "@t3tools/contracts";
import { AsyncResult, Atom } from "effect/reactivity";
import { useMessages } from "gt-react";
import { useContext } from "react";

import { agentSessionScan } from "../state/agentSessions";
import { environmentAtomList, environmentIdsKey } from "../state/environmentAtomList";
import { formatEnvironmentQueryError } from "../state/query";

const scanAtom = (environmentId: EnvironmentId) => agentSessionScan({ environmentId, input: {} });
const projectScansAtom = environmentAtomList("web-project-scans", scanAtom);
// Reading Claude Code, Codex and Pi transcripts is a choice, so nothing is scanned until the
// user asks. This stands in for a finished, empty scan until then.
const NOT_SCANNED = Atom.make(AsyncResult.success<null, never>(null)).pipe(
  Atom.withLabel("web-project-scans:not-scanned"),
);
const notScannedAtom = environmentAtomList("web-project-scans:not-scanned", () => NOT_SCANNED);

export function useProjectScans(environmentIds: readonly EnvironmentId[], enabled = true) {
  const resolve = useMessages();
  const registry = useContext(RegistryContext);
  const key = environmentIdsKey(environmentIds);
  const scansAtom = (enabled ? projectScansAtom(key) : notScannedAtom(key)) as Atom.Atom<
    ReadonlyArray<AsyncResult.AsyncResult<AgentSessionScanResult | null>>
  >;
  const results = useAtomValue(scansAtom);
  return environmentIds.map((environmentId, index) => {
    const result = results[index];
    if (result === undefined) {
      return {
        environmentId,
        data: null,
        error: null,
        isPending: false,
        refresh: () => {},
      };
    }
    return {
      environmentId,
      data: AsyncResult.getOrElse(result, () => null),
      error: result._tag === "Failure" ? formatEnvironmentQueryError(result.cause, resolve) : null,
      isPending: result.waiting || result._tag === "Initial",
      refresh: () => {
        if (enabled) registry.refresh(scanAtom(environmentId));
      },
    };
  });
}

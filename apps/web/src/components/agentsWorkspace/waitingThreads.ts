import { Atom } from "effect/reactivity";
import { useAtomValue } from "@effect/atom-react";

import { environmentThreadShells } from "~/state/threads";

/** Joined to one string, so readers re-render only when who waits changes. */
const waitingThreadKeysAtom = Atom.make((get) =>
  get(environmentThreadShells.quietThreadShellsAtom)
    .filter((shell) => shell.hasPendingApprovals || shell.hasPendingUserInput)
    .map((shell) => String(shell.id))
    .join("\n"),
);

/** The threads that wait on the user: a question or an approval. */
export function useWaitingThreadIds(): ReadonlySet<string> {
  const keys = useAtomValue(waitingThreadKeysAtom);
  return new Set(keys === "" ? [] : keys.split("\n"));
}

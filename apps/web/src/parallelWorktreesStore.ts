import type {
  EnvironmentId,
  ModelSelection,
  ProjectId,
  ProviderInteractionMode,
  RuntimeMode,
} from "@t3tools/contracts";
import { create } from "zustand";

/** Everything a fan-out needs from the thread the person started it in. */
export interface ParallelWorktreesRequest {
  readonly environmentId: EnvironmentId;
  readonly projectId: ProjectId;
  readonly projectTitle: string;
  readonly workspaceRoot: string;
  readonly baseBranch: string;
  readonly modelSelection: ModelSelection;
  readonly runtimeMode: RuntimeMode;
  readonly interactionMode: ProviderInteractionMode;
}

interface ParallelWorktreesState {
  readonly request: ParallelWorktreesRequest | null;
  readonly session: number;
}

const useParallelWorktreesStore = create<ParallelWorktreesState>(() => ({
  request: null,
  session: 0,
}));

export function openParallelWorktreesDialog(request: ParallelWorktreesRequest): void {
  useParallelWorktreesStore.setState((state) => ({ request, session: state.session + 1 }));
}

export function closeParallelWorktreesDialog(): void {
  useParallelWorktreesStore.setState({ request: null });
}

export function useParallelWorktreesRequest(): ParallelWorktreesRequest | null {
  return useParallelWorktreesStore((state) => state.request);
}

export function useParallelWorktreesSession(): number {
  return useParallelWorktreesStore((state) => state.session);
}

/**
 * The project whose teams the Agents page shows. A project lives in one environment, so the
 * remembered key includes the environment: two environments can carry the same project id.
 */
export const AGENTS_WORKSPACE_PROJECT_STORAGE_KEY = "t3code:agents-workspace-project:v1";

export interface AgentsWorkspaceProject {
  readonly environmentId: string;
  readonly id: string;
  readonly title: string;
  readonly workspaceRoot: string;
  readonly archivedAt?: string | null | undefined;
}

export interface AgentsWorkspaceProjectChoice<T extends AgentsWorkspaceProject> {
  readonly key: string;
  readonly project: T;
  readonly title: string;
  readonly subtitle: string;
}

export function agentsWorkspaceProjectKey(
  project: Pick<AgentsWorkspaceProject, "environmentId" | "id">,
): string {
  return `${project.environmentId}:${project.id}`;
}

/**
 * Resolves the remembered project, falling back to the first active project. A remembered
 * project that is removed or archived this session falls back too, so the page always opens.
 */
export function resolveAgentsWorkspaceProject<T extends AgentsWorkspaceProject>(
  projects: ReadonlyArray<T>,
  rememberedKey: string | null,
): T | null {
  if (projects.length === 0) return null;
  const active = projects.filter((project) => project.archivedAt == null);
  const pool = active.length > 0 ? active : projects;
  if (rememberedKey !== null) {
    const remembered = pool.find(
      (project) => agentsWorkspaceProjectKey(project) === rememberedKey,
    );
    if (remembered !== undefined) return remembered;
  }
  return pool[0] ?? null;
}

export function agentsWorkspaceProjectChoices<T extends AgentsWorkspaceProject>(
  projects: ReadonlyArray<T>,
): ReadonlyArray<AgentsWorkspaceProjectChoice<T>> {
  return projects
    .filter((project) => project.archivedAt == null)
    .map((project) => ({
      key: agentsWorkspaceProjectKey(project),
      project,
      title: project.title,
      subtitle: project.workspaceRoot,
    }));
}

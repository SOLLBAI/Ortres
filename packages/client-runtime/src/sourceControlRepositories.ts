import type { SourceControlAppRepository } from "@ortres/contracts";

/**
 * The server compares authorized repositories as `owner/name`, lowercased, whatever spelling a
 * clone URL, SSH remote or app listing came in as.
 */
export function normalizeSourceControlRepository(repository: string): string {
  return repository
    .trim()
    .toLowerCase()
    .replace(/\.git\/?$/, "")
    .split(/[/:]/)
    .filter((segment) => segment.length > 0)
    .slice(-2)
    .join("/");
}

export function isSourceControlRepositoryAuthorized(
  authorized: ReadonlyArray<string>,
  repository: string,
): boolean {
  const target = normalizeSourceControlRepository(repository);
  return authorized.some((entry) => normalizeSourceControlRepository(entry) === target);
}

export function setSourceControlRepositoryAuthorized(
  authorized: ReadonlyArray<string>,
  repository: string,
  allowed: boolean,
): ReadonlyArray<string> {
  const target = normalizeSourceControlRepository(repository);
  const remaining = authorized.filter(
    (entry) => normalizeSourceControlRepository(entry) !== target,
  );
  if (!allowed) return remaining;
  return [...remaining, target];
}

export interface SourceControlAppRepositoryAccountGroup {
  readonly account: string;
  readonly repositories: ReadonlyArray<SourceControlAppRepository>;
}

/** The app's reachable repositories per account, so a picker can name each account once. */
export function groupSourceControlAppRepositories(
  repositories: ReadonlyArray<SourceControlAppRepository>,
): ReadonlyArray<SourceControlAppRepositoryAccountGroup> {
  const accounts = new Map<string, SourceControlAppRepository[]>();
  for (const repository of repositories) {
    const group = accounts.get(repository.account);
    if (group === undefined) accounts.set(repository.account, [repository]);
    else group.push(repository);
  }
  return [...accounts]
    .sort(([left], [right]) => left.localeCompare(right))
    .map(([account, entries]) => ({
      account,
      repositories: [...entries].sort((left, right) =>
        left.nameWithOwner.localeCompare(right.nameWithOwner),
      ),
    }));
}

export function allSourceControlAppRepositoryNames(
  repositories: ReadonlyArray<SourceControlAppRepository>,
): ReadonlyArray<string> {
  return [
    ...new Set(
      repositories.map((repository) => normalizeSourceControlRepository(repository.nameWithOwner)),
    ),
  ].sort();
}

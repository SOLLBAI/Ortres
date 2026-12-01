import type { SourceControlAppRepository } from "@t3tools/contracts";

export function normalizeGitHubRepository(repository: string): string {
  return repository
    .trim()
    .toLowerCase()
    .replace(/\.git\/?$/, "")
    .split(/[/:]/)
    .filter((segment) => segment.length > 0)
    .slice(-2)
    .join("/");
}

export function isGitHubRepositoryAuthorized(
  authorized: ReadonlyArray<string>,
  repository: string,
): boolean {
  const target = normalizeGitHubRepository(repository);
  return authorized.some((entry) => normalizeGitHubRepository(entry) === target);
}

export function setGitHubRepositoryAuthorized(
  authorized: ReadonlyArray<string>,
  repository: string,
  allowed: boolean,
): ReadonlyArray<string> {
  const target = normalizeGitHubRepository(repository);
  const remaining = authorized.filter((entry) => normalizeGitHubRepository(entry) !== target);
  if (!allowed) return remaining;
  return [...remaining, target];
}

export interface GitHubRepositoryAccountGroup {
  readonly account: string;
  readonly repositories: ReadonlyArray<SourceControlAppRepository>;
}

export function groupGitHubRepositories(
  repositories: ReadonlyArray<SourceControlAppRepository>,
): ReadonlyArray<GitHubRepositoryAccountGroup> {
  const accounts = new Map<string, SourceControlAppRepository[]>();
  for (const repository of repositories) {
    const group = accounts.get(repository.account);
    if (group === undefined) accounts.set(repository.account, [repository]);
    else group.push(repository);
  }
  return [...accounts]
    .toSorted(([left], [right]) => left.localeCompare(right))
    .map(([account, entries]) => ({
      account,
      repositories: entries.toSorted((left, right) =>
        left.nameWithOwner.localeCompare(right.nameWithOwner),
      ),
    }));
}

export function allGitHubRepositoryNames(
  repositories: ReadonlyArray<SourceControlAppRepository>,
): ReadonlyArray<string> {
  return [
    ...new Set(
      repositories.map((repository) => normalizeGitHubRepository(repository.nameWithOwner)),
    ),
  ].toSorted();
}

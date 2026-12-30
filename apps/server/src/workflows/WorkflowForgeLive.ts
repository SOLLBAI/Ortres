// `WorkflowForge` over the services the app's own Issues and Pull requests pages read.
import { type IssueRef, type PullRequestRef, ProjectId } from "@ortres/contracts";
import * as Effect from "effect/Effect";
import * as Layer from "effect/Layer";
import * as Option from "effect/Option";

import * as IssueService from "../issue/IssueService.ts";
import * as ProjectService from "../project/ProjectService.ts";
import * as PullRequestService from "../pullRequest/PullRequestService.ts";
import { sourceControlDefinitions } from "../sourceControl/sourceControlDefinitions.ts";
import {
  normalizeThreadPullRequestKey,
  threadPullRequestsOf,
} from "../sourceControl/threadPullRequests.ts";
import { issueReference, noteReference, pullRequestReference } from "./runReferences.ts";
import { isProjectPath } from "./WorkflowAgents.ts";
import {
  type IssueAddress,
  type PullRequestAddress,
  WorkflowForge,
  WorkflowForgeError,
} from "./WorkflowForge.ts";

type PullRequestSeen = Parameters<typeof pullRequestReference>[1];
/** A pull request as a run's reference, under the key every way of naming it shares. */
export const pullRequestReferenceOf = (
  ref: Pick<PullRequestRef, "projectId" | "host" | "repository" | "number">,
  seen?: PullRequestSeen,
) =>
  pullRequestReference(
    {
      projectId: ref.projectId,
      ...normalizeThreadPullRequestKey({
        host: ref.host ?? "",
        repository: ref.repository,
        number: ref.number,
        ...(seen?.url === undefined ? {} : { url: seen.url }),
      }),
    },
    seen,
  );

/** The pull requests linked to a thread from `sinceMillis` on, as references of its step. */
export const linkedPullRequestReferences = (
  thread: Parameters<typeof threadPullRequestsOf>[0] & { readonly projectId: ProjectId },
  sinceMillis: number | undefined,
) =>
  threadPullRequestsOf(thread)
    .filter(
      (link) =>
        link.source !== "stack-dismissed" &&
        (sinceMillis === undefined || Date.parse(link.linkedAt) >= sinceMillis),
    )
    .map((link) =>
      pullRequestReferenceOf(
        {
          projectId: thread.projectId,
          host: link.host,
          repository: link.repository,
          number: link.number,
        },
        link.snapshot === null
          ? { url: link.url }
          : { url: link.url, title: link.snapshot.title, state: link.snapshot.state },
      ),
    );

const failed =
  (what: string) =>
  (cause: unknown): WorkflowForgeError =>
    new WorkflowForgeError({
      reason: `${what}: ${cause instanceof Error ? cause.message : String(cause)}`,
    });

export const layer = Layer.effect(
  WorkflowForge,
  Effect.gen(function* () {
    const issues = yield* IssueService.IssueService;
    const pullRequests = yield* PullRequestService.PullRequestService;
    const projects = yield* ProjectService.ProjectService;

    const projectIdOf = Effect.fn("WorkflowForge.projectIdOf")(function* (project: string) {
      if (!isProjectPath(project)) return ProjectId.make(project);
      const found = yield* projects
        .getByWorkspaceRoot(project)
        .pipe(Effect.mapError(failed("Could not read the project")));
      if (Option.isNone(found)) {
        return yield* new WorkflowForgeError({ reason: `No project is registered at ${project}.` });
      }
      return found.value.id;
    });

    const issueRef = Effect.fn("WorkflowForge.issueRef")(function* (issue: IssueAddress) {
      if (!("project" in issue)) {
        return {
          projectId: issue.projectId,
          tracker: issue.tracker,
          host: issue.host,
          scope: issue.scope,
          key: issue.key,
        } satisfies IssueRef;
      }
      const resolved = yield* issues
        .resolveUrl(issue.url, yield* projectIdOf(issue.project))
        .pipe(Effect.mapError(failed(`Could not find the issue at ${issue.url}`)));
      return {
        projectId: resolved.projectId,
        tracker: resolved.tracker,
        host: resolved.host,
        scope: resolved.scope,
        key: resolved.key,
      } satisfies IssueRef;
    });

    const pullRequestRef = Effect.fn("WorkflowForge.pullRequestRef")(function* (
      pullRequest: PullRequestAddress,
    ) {
      if (!("project" in pullRequest)) {
        return {
          projectId: pullRequest.projectId,
          host: pullRequest.host,
          repository: pullRequest.repository,
          number: pullRequest.number,
        } satisfies PullRequestRef;
      }
      const parsed = sourceControlDefinitions.parseChangeRequestUrl(pullRequest.url)?.link;
      if (parsed === undefined) {
        return yield* new WorkflowForgeError({
          reason: `${pullRequest.url} is not a pull request address.`,
        });
      }
      const key = normalizeThreadPullRequestKey(parsed);
      return {
        projectId: yield* projectIdOf(pullRequest.project),
        host: key.host,
        repository: key.repository,
        number: key.number,
      } satisfies PullRequestRef;
    });

    // An address that is a whole listing row already says what the item is called.
    const seenOf = (address: object) => ({
      ...("title" in address && typeof address.title === "string" ? { title: address.title } : {}),
      ...("url" in address && typeof address.url === "string" ? { url: address.url } : {}),
    });
    const issueTouched = (ref: IssueRef, address: IssueAddress) =>
      noteReference({ ...issueReference(ref), ...seenOf(address) });
    const pullRequestTouched = (ref: PullRequestRef, seen: PullRequestSeen) =>
      noteReference(pullRequestReferenceOf(ref, seen));

    return WorkflowForge.of({
      issues: {
        list: Effect.fn("WorkflowForge.issues.list")(function* (query) {
          const result = yield* issues
            .list({
              projectId: yield* projectIdOf(query.project),
              state: query.state ?? "open",
              ...(query.labels === undefined ? {} : { labels: [...query.labels] }),
              ...(query.query === undefined ? {} : { query: query.query }),
              ...(query.assignee === undefined ? {} : { assignee: query.assignee }),
              ...(query.sort === undefined ? {} : { sort: query.sort }),
              ...(query.limit === undefined ? {} : { limit: query.limit }),
            })
            .pipe(Effect.mapError(failed("Could not list issues")));
          // A listing answers with what it could read. One that read nothing is a failure.
          const problem = result.errors[0];
          if (result.entries.length === 0 && problem !== undefined) {
            return yield* new WorkflowForgeError({
              reason: `Could not list issues: ${problem.message}`,
            });
          }
          return result.entries;
        }),
        read: Effect.fn("WorkflowForge.issues.read")(function* (issue) {
          const ref = yield* issueRef(issue);
          const detail = yield* issues
            .detail(ref)
            .pipe(Effect.mapError(failed("Could not read the issue")));
          yield* noteReference(issueReference(ref, detail));
          return detail;
        }),
        comment: Effect.fn("WorkflowForge.issues.comment")(function* (issue, body) {
          const ref = yield* issueRef(issue);
          yield* issues
            .comment({ ...ref, body })
            .pipe(Effect.mapError(failed("Could not comment on the issue")));
          yield* issueTouched(ref, issue);
        }),
        setState: Effect.fn("WorkflowForge.issues.setState")(function* (issue, state) {
          const ref = yield* issueRef(issue);
          yield* issues
            .setState({ ...ref, state })
            .pipe(Effect.mapError(failed("Could not change the issue's state")));
          yield* issueTouched(ref, issue);
        }),
        create: Effect.fn("WorkflowForge.issues.create")(function* (input) {
          const scope = yield* issues
            .projectScope(yield* projectIdOf(input.project))
            .pipe(Effect.mapError(failed("Could not find the project's issue tracker")));
          const created = yield* issues
            .create({
              projectId: scope.projectId,
              tracker: scope.tracker,
              host: scope.host,
              scope: scope.scope,
              title: input.title,
              body: input.body ?? "",
              labels: [...(input.labels ?? [])],
              assignees: [...(input.assignees ?? [])],
            })
            .pipe(Effect.mapError(failed("Could not file the issue")));
          yield* noteReference({
            ...issueReference({ ...scope, key: created.key }),
            title: input.title,
            url: created.url,
            state: "open",
          });
          return created;
        }),
      },
      pullRequests: {
        list: Effect.fn("WorkflowForge.pullRequests.list")(function* (query) {
          const result = yield* pullRequests
            .list({
              projectId: yield* projectIdOf(query.project),
              state: query.state ?? "open",
              ...(query.query === undefined ? {} : { query: query.query }),
              ...(query.limit === undefined ? {} : { limit: query.limit }),
            })
            .pipe(Effect.mapError(failed("Could not list pull requests")));
          const problem = result.errors[0];
          if (result.entries.length === 0 && problem !== undefined) {
            return yield* new WorkflowForgeError({
              reason: `Could not list pull requests: ${problem.message}`,
            });
          }
          return result.entries;
        }),
        read: Effect.fn("WorkflowForge.pullRequests.read")(function* (pullRequest) {
          const ref = yield* pullRequestRef(pullRequest);
          // Fresh, not a held copy: checks that passed before a push must not end a wait after it.
          const detail = yield* pullRequests
            .detail({ ...ref, allowStale: false })
            .pipe(Effect.mapError(failed("Could not read the pull request")));
          yield* pullRequestTouched(ref, detail);
          return detail;
        }),
        comment: Effect.fn("WorkflowForge.pullRequests.comment")(function* (pullRequest, body) {
          const ref = yield* pullRequestRef(pullRequest);
          yield* pullRequests
            .comment({ ...ref, body })
            .pipe(Effect.mapError(failed("Could not comment on the pull request")));
          yield* pullRequestTouched(ref, seenOf(pullRequest));
        }),
        act: Effect.fn("WorkflowForge.pullRequests.act")(function* (pullRequest, action, options) {
          const ref = yield* pullRequestRef(pullRequest);
          yield* pullRequests
            .runAction({
              ...ref,
              action,
              ...(options?.mergeMethod === undefined ? {} : { mergeMethod: options.mergeMethod }),
            })
            .pipe(Effect.mapError(failed(`Could not ${action} the pull request`)));
          yield* pullRequestTouched(ref, seenOf(pullRequest));
        }),
      },
    });
  }),
);

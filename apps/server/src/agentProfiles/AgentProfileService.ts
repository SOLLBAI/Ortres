// @effect-diagnostics nodeBuiltinImport:off - revisions hash file bytes, and size checks need lstat
// before the guarded read, which the FileSystem service does not expose.
import * as NodeCrypto from "node:crypto";
import * as NodeFS from "node:fs";

import {
  AGENT_PROFILE_INSTRUCTIONS_MAX_LENGTH,
  AGENT_PROFILE_MAX_COUNT,
  type AgentProfile,
  type AgentProfileCreateInput,
  AgentProfileError,
  type AgentProfileFields,
  AgentProfileFile,
  type AgentProfileId,
  type AgentProfileIssue,
  type AgentProfileSetArchivedInput,
  type AgentProfileUpdateInput,
  agentProfileIdFromName,
  isAgentProfileId,
} from "@ortres/contracts";
import { fromJsonStringPretty } from "@ortres/shared/schemaJson";
import * as Cause from "effect/Cause";
import * as Context from "effect/Context";
import * as DateTime from "effect/DateTime";
import * as Deferred from "effect/Deferred";
import * as Duration from "effect/Duration";
import * as Effect from "effect/Effect";
import * as Equal from "effect/Equal";
import * as Exit from "effect/Exit";
import * as FileSystem from "effect/FileSystem";
import * as Layer from "effect/Layer";
import * as PubSub from "effect/PubSub";
import * as Ref from "effect/Ref";
import * as Schema from "effect/Schema";
import * as Scope from "effect/Scope";
import * as Semaphore from "effect/Semaphore";
import * as Stream from "effect/Stream";

import * as ServerConfig from "../config.ts";
import { readThemeFileGuarded } from "../environmentTheme.ts";
import { watchDirectoryPath } from "../watchDirectoryReplacements.ts";

const PROFILE_FILE_SUFFIX = ".json";
/** Ids deleted for good. Its name is not a valid id, so the profile scan skips it. */
const RETIRED_IDS_FILE = ".retired-ids.json";
/** Fits the longest instructions in any JSON encoding, at up to 6 bytes per character. */
const MAX_PROFILE_FILE_BYTES = 6 * AGENT_PROFILE_INSTRUCTIONS_MAX_LENGTH + 16 * 1024;
const MAX_RETIRED_IDS_BYTES = 1024 * 1024;

const decodeProfileFileExit = Schema.decodeUnknownExit(Schema.fromJsonString(AgentProfileFile));
const encodeProfileFile = Schema.encodeEffect(fromJsonStringPretty(AgentProfileFile));
const RetiredIds = Schema.Array(Schema.String);
const decodeRetiredIdsExit = Schema.decodeUnknownExit(Schema.fromJsonString(RetiredIds));
const encodeRetiredIds = Schema.encodeEffect(fromJsonStringPretty(RetiredIds));

export interface StoredAgentProfile {
  readonly id: AgentProfileId;
  readonly revision: string;
  readonly file: AgentProfileFile;
}

export interface AgentProfileSnapshot {
  readonly profiles: ReadonlyArray<StoredAgentProfile>;
  readonly issues: ReadonlyArray<AgentProfileIssue>;
  readonly directory: string;
}

interface PublishedSnapshot {
  readonly seq: number;
  readonly snapshot: AgentProfileSnapshot;
  readonly retired: ReadonlySet<string>;
  readonly retiredCorrupt: boolean;
  /** Profile and issue files, the count the cap applies to. */
  readonly fileCount: number;
}

/** A launch named a profile it cannot start as, before any thread exists. */
export class AgentProfileNotLaunchableError extends Schema.TaggedError<AgentProfileNotLaunchableError>()(
  "AgentProfileNotLaunchableError",
  {
    profileId: Schema.String,
    reason: Schema.Literals(["unknown", "archived", "unusable"]),
    profileName: Schema.optional(Schema.String),
  },
) {
  override get message(): string {
    if (this.reason === "archived") {
      return `The agent profile "${this.profileName ?? this.profileId}" is archived, so it cannot start a thread. Restore it or pick another profile.`;
    }
    if (this.reason === "unusable") {
      return `The agent profile "${this.profileId}" is unusable. Fix or delete its file, then retry.`;
    }
    return `No agent profile "${this.profileId}" exists. Call t3_agent_profiles to list the available profiles.`;
  }
}

export class AgentProfileService extends Context.Service<
  AgentProfileService,
  {
    readonly list: Effect.Effect<AgentProfileSnapshot, AgentProfileError>;
    /** The last published profile, archived ones included; no disk read. */
    readonly find: (id: AgentProfileId) => Effect.Effect<StoredAgentProfile | undefined>;
    /** The profile a new thread may start as, or a clear refusal. */
    readonly requireLaunchable: (
      id: AgentProfileId,
    ) => Effect.Effect<StoredAgentProfile, AgentProfileError | AgentProfileNotLaunchableError>;
    readonly create: (
      input: AgentProfileCreateInput,
    ) => Effect.Effect<StoredAgentProfile, AgentProfileError>;
    readonly update: (
      input: AgentProfileUpdateInput,
    ) => Effect.Effect<StoredAgentProfile, AgentProfileError>;
    readonly setArchived: (
      input: AgentProfileSetArchivedInput,
    ) => Effect.Effect<StoredAgentProfile, AgentProfileError>;
    readonly delete: (id: AgentProfileId) => Effect.Effect<void, AgentProfileError>;
    /**
     * Runs `effect`, another process's write, while nothing here reads or writes the folder, then
     * publishes what it left.
     */
    readonly withFolderLock: (effect: Effect.Effect<void>) => Effect.Effect<void>;
    /** Subscribes before reading to retain changes during connection. */
    readonly streamChanges: Stream.Stream<AgentProfileSnapshot>;
  }
>()("ortres/agentProfiles/AgentProfileService") {}

const agentProfileRevision = (contents: string): string =>
  NodeCrypto.createHash("sha256").update(contents).digest("base64url").slice(0, 16);

/** The profile as one connection sees it; instructions stay on the server without `canRead`. */
export const toWireAgentProfile = (
  stored: StoredAgentProfile,
  instructionsVisible: boolean,
): AgentProfile => ({
  ...stored.file,
  id: stored.id,
  revision: stored.revision,
  instructions: instructionsVisible ? stored.file.instructions : "",
  instructionsVisible,
  instructionsLength: stored.file.instructions.length,
});

const fileSize = (filePath: string): number | null => {
  try {
    const info = NodeFS.lstatSync(filePath);
    return info.isFile() ? info.size : null;
  } catch {
    return null;
  }
};

const readRetiredIds = Effect.fn(function* (directory: string) {
  const raw = readThemeFileGuarded(`${directory}/${RETIRED_IDS_FILE}`, MAX_RETIRED_IDS_BYTES);
  if (raw === null || raw.trim() === "") return { retired: new Set<string>(), corrupt: false };
  const decoded = decodeRetiredIdsExit(raw);
  if (decoded._tag === "Failure") {
    yield* Effect.logWarning("ignoring unreadable retired agent profile ids", {
      path: `${directory}/${RETIRED_IDS_FILE}`,
      detail: Cause.pretty(decoded.cause),
    });
    return { retired: new Set<string>(), corrupt: true };
  }
  return { retired: new Set(decoded.value), corrupt: false };
});

const readAgentProfiles = Effect.fn(function* (
  directory: string,
  onPathMissing: Effect.Effect<void> = Effect.void,
) {
  const fs = yield* FileSystem.FileSystem;
  const entries = yield* Effect.catch(fs.readDirectory(directory), (error) =>
    Effect.as(error.reason._tag === "NotFound" ? onPathMissing : Effect.void, []),
  );
  const { retired, corrupt: retiredCorrupt } = yield* readRetiredIds(directory);
  const profiles: Array<StoredAgentProfile> = [];
  const issues: Array<AgentProfileIssue> = [];
  let fileCount = 0;
  const ids = entries
    .filter((entry) => entry.endsWith(PROFILE_FILE_SUFFIX))
    .map((entry) => entry.slice(0, -PROFILE_FILE_SUFFIX.length))
    .toSorted();
  for (const id of ids) {
    const entry = `${id}${PROFILE_FILE_SUFFIX}`;
    if (!isAgentProfileId(id)) continue;

    fileCount += 1;
    if (fileCount > AGENT_PROFILE_MAX_COUNT) {
      yield* Effect.logWarning("ignoring agent profile files past the limit", {
        path: directory,
        limit: AGENT_PROFILE_MAX_COUNT,
      });
      break;
    }

    if (retired.has(id)) {
      issues.push({ id, reason: "retired-id" });
      continue;
    }
    const filePath = `${directory}/${entry}`;
    const size = fileSize(filePath);
    if (size !== null && size > MAX_PROFILE_FILE_BYTES) {
      issues.push({ id, reason: "too-large" });
      continue;
    }
    const raw = readThemeFileGuarded(filePath, MAX_PROFILE_FILE_BYTES);
    if (raw === null) {
      issues.push({ id, reason: "unreadable" });
      continue;
    }
    const decoded = decodeProfileFileExit(raw);
    if (decoded._tag === "Failure") {
      yield* Effect.logWarning("ignoring invalid agent profile", {
        path: filePath,
        detail: Cause.pretty(decoded.cause),
      });
      issues.push({ id, reason: "invalid" });
      continue;
    }
    profiles.push({ id, revision: agentProfileRevision(raw), file: decoded.value });
  }
  return {
    snapshot: { profiles, issues, directory },
    retired,
    retiredCorrupt,
    fileCount: Math.min(fileCount, AGENT_PROFILE_MAX_COUNT),
  };
});

const fieldsOf = (input: AgentProfileFields): AgentProfileFields => ({
  name: input.name,
  instructions: input.instructions,
  ...(input.icon === undefined ? {} : { icon: input.icon }),
  ...(input.accentColor === undefined ? {} : { accentColor: input.accentColor }),
  ...(input.description === undefined || input.description.trim() === ""
    ? {}
    : { description: input.description }),
  ...(input.modelSelection === undefined ? {} : { modelSelection: input.modelSelection }),
  ...(input.runtimeMode === undefined ? {} : { runtimeMode: input.runtimeMode }),
  ...(input.interactionMode === undefined ? {} : { interactionMode: input.interactionMode }),
});

const sameIds = (left: ReadonlySet<string>, right: ReadonlySet<string>) =>
  left.size === right.size && [...left].every((id) => right.has(id));

const make = Effect.gen(function* () {
  const { agentProfilesDir } = yield* ServerConfig.ServerConfig;
  const fs = yield* FileSystem.FileSystem;
  const changes = yield* PubSub.sliding<PublishedSnapshot>(1);
  const published = yield* Ref.make<PublishedSnapshot>({
    seq: 0,
    snapshot: { profiles: [], issues: [], directory: agentProfilesDir },
    retired: new Set(),
    retiredCorrupt: false,
    fileCount: 0,
  });
  const pathMissing = yield* Ref.make(false);
  const refreshSemaphore = yield* Semaphore.make(1);
  // Writes share a staging path and check the count and ids they read, so they go one at a time.
  const mutateSemaphore = yield* Semaphore.make(1);
  const watcherScope = yield* Scope.make("sequential");
  yield* Effect.addFinalizer(() => Scope.close(watcherScope, Exit.void));

  const refresh = refreshSemaphore.withPermits(1)(
    Effect.gen(function* () {
      const previous = yield* Ref.get(published);
      const read = yield* readAgentProfiles(agentProfilesDir, Ref.set(pathMissing, true)).pipe(
        Effect.provideService(FileSystem.FileSystem, fs),
      );
      // Detect profiles whose files were deleted outside the service (manual file delete,
      // OS cleanup, etc.). Their ids must be retired so a later create cannot reuse them.
      const previouslyKnown = new Set<string>([
        ...previous.snapshot.profiles.map((profile) => profile.id),
        ...previous.snapshot.issues.map((issue) => issue.id),
      ]);
      const currentlyKnown = new Set<string>([
        ...read.snapshot.profiles.map((profile) => profile.id),
        ...read.snapshot.issues.map((issue) => issue.id),
      ]);
      const manuallyDeleted = [...previouslyKnown].filter(
        (id) => !currentlyKnown.has(id) && !read.retired.has(id),
      );
      let retired = read.retired;
      if (manuallyDeleted.length > 0 && !read.retiredCorrupt) {
        const updatedRetired = new Set([...retired, ...manuallyDeleted]);
        const contents = yield* encodeRetiredIds([...updatedRetired].toSorted()).pipe(
          Effect.mapError(unavailable()),
        );
        yield* writeAtomically(`${agentProfilesDir}/${RETIRED_IDS_FILE}`, contents).pipe(
          Effect.mapError(unavailable()),
        );
        retired = updatedRetired;
      }
      const [changed, next] = yield* Ref.modify(
        published,
        (previous): readonly [readonly [boolean, PublishedSnapshot], PublishedSnapshot] => {
          if (
            Equal.equals(previous.snapshot, read.snapshot) &&
            sameIds(previous.retired, retired) &&
            previous.fileCount === read.fileCount
          ) {
            return [[false, previous], previous];
          }
          const updated: PublishedSnapshot = {
            seq: previous.seq + 1,
            ...read,
            retired,
          };
          return [[true, updated], updated];
        },
      );
      if (changed) yield* PubSub.publish(changes, next).pipe(Effect.asVoid);
      return next;
    }),
  );

  yield* fs
    .makeDirectory(agentProfilesDir, { recursive: true })
    .pipe(Effect.ignoreCause({ log: true }));

  const watchDirectory = (directory: string) =>
    Stream.unwrap(
      Effect.gen(function* () {
        const ready = yield* Deferred.make<void>();
        const markReady = () => Deferred.doneUnsafe(ready, Exit.void);
        const events = fs.watch(directory, { onReady: markReady }).pipe(
          Stream.as(undefined),
          Stream.catchIf(
            (error) => error.reason._tag === "NotFound",
            () => Stream.empty,
          ),
          Stream.ignoreCause({ log: true }),
          Stream.ensuring(Effect.sync(markReady)),
        );
        return Stream.merge(events, Stream.fromEffect(Deferred.await(ready)));
      }),
    );

  const watchEvents = watchDirectoryPath(
    agentProfilesDir,
    watchDirectory(agentProfilesDir),
    Ref.getAndSet(pathMissing, false),
  ).pipe(
    // A save emits several events, and fs.watch can fire before content is flushed.
    Stream.debounce(Duration.millis(100)),
  );

  yield* refresh;
  yield* Stream.runForEach(watchEvents, () => refresh.pipe(Effect.ignoreCause({ log: true }))).pipe(
    Effect.ignoreCause({ log: true }),
    Effect.forkIn(watcherScope),
    Effect.asVoid,
  );

  const pathFor = (id: string) => `${agentProfilesDir}/${id}${PROFILE_FILE_SUFFIX}`;

  const unavailable = (profileId?: AgentProfileId) => (cause: unknown) =>
    new AgentProfileError({
      reason: "unavailable",
      ...(profileId === undefined ? {} : { profileId }),
      cause,
    });

  /** Atomic replace: the watcher reads only `.json` names, so it never sees a half-written file. */
  const writeAtomically = (destination: string, contents: string) => {
    const staging = `${destination}.staging-${process.pid}`;
    return fs.makeDirectory(agentProfilesDir, { recursive: true }).pipe(
      Effect.andThen(fs.remove(staging, { force: true })),
      // Exclusive create: a link left at the staging path is removed, never written through.
      Effect.andThen(fs.writeFileString(staging, contents, { flag: "wx" })),
      Effect.andThen(fs.rename(staging, destination)),
      Effect.tapError(() => fs.remove(staging, { force: true }).pipe(Effect.ignore)),
    );
  };

  const writeProfile = Effect.fnUntraced(function* (id: AgentProfileId, file: AgentProfileFile) {
    const contents = yield* encodeProfileFile(file).pipe(Effect.mapError(unavailable(id)));
    yield* writeAtomically(pathFor(id), contents).pipe(Effect.mapError(unavailable(id)));
    const next = yield* refresh;
    const stored = next.snapshot.profiles.find((profile) => profile.id === id);
    if (stored === undefined) return yield* unavailable(id)(undefined);
    return stored;
  });

  const nowIso = Effect.map(DateTime.now, DateTime.formatIso);

  const requireProfile = Effect.fnUntraced(function* (id: AgentProfileId) {
    const { snapshot } = yield* refresh;
    const stored = snapshot.profiles.find((profile) => profile.id === id);
    if (stored === undefined) {
      return yield* new AgentProfileError({ reason: "not-found", profileId: id });
    }
    return stored;
  });

  const create: AgentProfileService["Service"]["create"] = Effect.fn("AgentProfileService.create")(
    function* (input) {
      return yield* mutateSemaphore.withPermits(1)(
        Effect.gen(function* () {
          const current = yield* refresh;
          if (current.fileCount >= AGENT_PROFILE_MAX_COUNT) {
            return yield* new AgentProfileError({ reason: "limit-reached" });
          }
          const taken = new Set<string>([
            ...current.retired,
            ...current.snapshot.profiles.map((profile) => profile.id),
            ...current.snapshot.issues.map((issue) => issue.id),
          ]);
          const base = agentProfileIdFromName(input.name);
          let candidate = base;
          let suffix = 2;
          while (taken.has(candidate) || fileSize(pathFor(candidate)) !== null) {
            candidate = `${base}-${suffix}`;
            suffix += 1;
          }
          if (!isAgentProfileId(candidate)) return yield* unavailable()(undefined);
          const now = yield* nowIso;
          return yield* writeProfile(candidate, {
            ...fieldsOf(input),
            createdAt: now,
            updatedAt: now,
            archivedAt: null,
          });
        }),
      );
    },
  );

  const update: AgentProfileService["Service"]["update"] = Effect.fn("AgentProfileService.update")(
    function* (input) {
      return yield* mutateSemaphore.withPermits(1)(
        Effect.gen(function* () {
          const stored = yield* requireProfile(input.id);
          if (stored.revision !== input.expectedRevision) {
            return yield* new AgentProfileError({ reason: "stale-revision", profileId: input.id });
          }
          return yield* writeProfile(input.id, {
            ...fieldsOf(input),
            createdAt: stored.file.createdAt,
            updatedAt: yield* nowIso,
            archivedAt: stored.file.archivedAt,
          });
        }),
      );
    },
  );

  const setArchived: AgentProfileService["Service"]["setArchived"] = Effect.fn(
    "AgentProfileService.setArchived",
  )(function* (input) {
    return yield* mutateSemaphore.withPermits(1)(
      Effect.gen(function* () {
        const stored = yield* requireProfile(input.id);
        if ((stored.file.archivedAt !== null) === input.archived) return stored;
        const now = yield* nowIso;
        return yield* writeProfile(input.id, {
          ...stored.file,
          archivedAt: input.archived ? now : null,
        });
      }),
    );
  });

  const deleteProfile: AgentProfileService["Service"]["delete"] = Effect.fn(
    "AgentProfileService.delete",
  )(function* (id) {
    yield* mutateSemaphore.withPermits(1)(
      Effect.gen(function* () {
        const { snapshot, retired } = yield* refresh;
        const stored = snapshot.profiles.find((profile) => profile.id === id);
        const issue = snapshot.issues.find((candidate) => candidate.id === id);
        if (stored === undefined && issue === undefined) {
          return yield* new AgentProfileError({ reason: "not-found", profileId: id });
        }
        if (stored !== undefined && stored.file.archivedAt === null) {
          return yield* new AgentProfileError({ reason: "not-archived", profileId: id });
        }
        // Retire the id first, so a failed removal never frees it for reuse. Preserve a
        // corrupt retired list on disk instead of wiping it: the bytes may be recoverable.
        if (!retired.has(id)) {
          const retiredRaw = readThemeFileGuarded(
            `${agentProfilesDir}/${RETIRED_IDS_FILE}`,
            MAX_RETIRED_IDS_BYTES,
          );
          const corrupt =
            retiredRaw !== null &&
            retiredRaw.trim() !== "" &&
            decodeRetiredIdsExit(retiredRaw)._tag === "Failure";
          if (!corrupt) {
            const contents = yield* encodeRetiredIds([...retired, id].toSorted()).pipe(
              Effect.mapError(unavailable(id)),
            );
            yield* writeAtomically(`${agentProfilesDir}/${RETIRED_IDS_FILE}`, contents).pipe(
              Effect.mapError(unavailable(id)),
            );
          }
        }
        yield* fs.remove(pathFor(id), { force: true }).pipe(Effect.mapError(unavailable(id)));
        yield* refresh;
      }),
    );
  });

  const requireLaunchable: AgentProfileService["Service"]["requireLaunchable"] = Effect.fn(
    "AgentProfileService.requireLaunchable",
  )(function* (id) {
    const current = yield* refresh;
    const stored = current.snapshot.profiles.find((profile) => profile.id === id);
    if (stored === undefined) {
      return yield* new AgentProfileNotLaunchableError({
        profileId: id,
        reason: current.snapshot.issues.some((issue) => issue.id === id) ? "unusable" : "unknown",
      });
    }
    if (stored.file.archivedAt !== null) {
      return yield* new AgentProfileNotLaunchableError({
        profileId: id,
        reason: "archived",
        profileName: stored.file.name,
      });
    }
    return stored;
  });

  return {
    list: Effect.map(refresh, (state) => state.snapshot),
    find: (id) =>
      Effect.map(Ref.get(published), (state) =>
        state.snapshot.profiles.find((profile) => profile.id === id),
      ),
    requireLaunchable,
    create,
    update,
    setArchived,
    delete: deleteProfile,
    withFolderLock: (effect) => {
      const published = refresh.pipe(Effect.ignoreCause({ log: true }));
      return mutateSemaphore.withPermits(1)(
        // Retires the ids of files deleted by hand before `effect` reads the list of them.
        published.pipe(
          Effect.andThen(refreshSemaphore.withPermits(1)(effect)),
          Effect.ensuring(published),
        ),
      );
    },
    get streamChanges() {
      return Stream.unwrap(
        Effect.gen(function* () {
          const subscription = yield* PubSub.subscribe(changes);
          // Read the already-published snapshot instead of rescanning the folder
          // synchronously, which would block the stream on a large profile directory.
          const current = yield* Ref.get(published);
          return Stream.concat(
            Stream.make(current.snapshot),
            Stream.fromSubscription(subscription).pipe(
              Stream.filter((update) => update.seq > current.seq),
              Stream.map((update) => update.snapshot),
            ),
          );
        }),
      );
    },
  } satisfies AgentProfileService["Service"];
});

export const layer = Layer.effect(AgentProfileService, make);

export const AGENT_PROFILE_CONTEXT_KEY = "agent_profile";

/** The profile's instructions as a provider turn sends them. Archived profiles still apply. */
export const agentProfileModelContext = Effect.fn("AgentProfileService.modelContext")(function* (
  service: AgentProfileService["Service"],
  profileId: AgentProfileId | undefined,
) {
  if (profileId === undefined) return [];
  const stored = yield* service.find(profileId);
  if (stored === undefined || stored.file.instructions.trim() === "") return [];
  return [
    {
      key: AGENT_PROFILE_CONTEXT_KEY,
      trusted: true,
      text: `The user runs this thread as the agent "${stored.file.name}". Follow these instructions for the whole thread:\n\n${stored.file.instructions}`,
    },
  ];
});

/** No profiles, for runtimes that do not read them. */
export const layerEmpty = Layer.mock(AgentProfileService)({
  list: Effect.succeed({ profiles: [], issues: [], directory: "" }),
  find: () => Effect.undefined,
  requireLaunchable: (id) =>
    Effect.fail(new AgentProfileNotLaunchableError({ profileId: id, reason: "unknown" })),
  streamChanges: Stream.make({ profiles: [], issues: [], directory: "" }),
});

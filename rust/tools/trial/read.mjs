/** Reads all that a server has over the protocol of the app, and compares two servers. */
import * as NodeCrypto from "node:crypto";

import { unwrapExit } from "../scenarios/harness.mjs";

const LIMIT_MS = 10 * 60_000;

/** What went wrong, by its name alone: a message can quote what a person wrote. */
export function nameOf(error) {
  const name = /"_tag":"(\w+)"/.exec(error?.message ?? "")?.[1] ?? error?.constructor?.name;
  return /^\w{1,80}$/.test(name ?? "") ? name : "Error";
}

function inTime(promise) {
  let timer;
  const late = new Promise((_, reject) => {
    timer = setTimeout(() => reject(new Error("no answer in 10 minutes")), LIMIT_MS);
  });
  return Promise.race([promise, late]).finally(() => clearTimeout(timer));
}

const ask = async (client, tag, payload = {}) =>
  unwrapExit(await inTime(client.request(tag, payload)), tag);

/** The first value of a stream for which `find` has an answer. The stream goes on if `keep`. */
function first(client, tag, payload, { find = (value) => value, keep = false } = {}) {
  let stream;
  const found = new Promise((resolve, reject) => {
    stream = client.stream(
      tag,
      payload,
      (value) => {
        const answer = find(value);
        if (answer !== undefined) resolve(answer);
      },
      (exit) => {
        try {
          unwrapExit(exit, tag);
          reject(new Error(`${tag} ended`));
        } catch (error) {
          reject(error);
        }
      },
    );
  });
  return inTime(found).finally(() => {
    if (!keep) stream.interrupt();
  });
}

const snapshotOf = (item) => (item.kind === "snapshot" ? item : undefined);

async function readTasks(client, projectId) {
  const tasks = [];
  let cursor;
  do {
    const page = await first(client, "tasks.subscribe", {
      projectId,
      ...(cursor === undefined ? {} : { cursor }),
    });
    tasks.push(...page.tasks.map(({ id }) => id));
    cursor = page.nextCursor;
  } while (cursor !== undefined);
  return tasks;
}

/** Evenly over the threads from the shortest to the longest, so that both ends are in it. */
export function chooseSample(messages, unfinished, size) {
  const whole = [...messages]
    .filter(([id]) => !unfinished.has(id))
    .toSorted(([a, x], [b, y]) => x.length - y.length || (a < b ? -1 : 1))
    .map(([id]) => id);
  if (whole.length <= size) return whole;
  const step = (whole.length - 1) / Math.max(size - 1, 1);
  return Array.from({ length: size }, (_, nth) => whole[Math.round(nth * step)]);
}

const missingFrom = (expected, read) => {
  const there = new Set(read);
  return expected.filter((id) => !there.has(id));
};
const compared = (expected, read) => ({
  source: expected.length,
  readable: expected.length - missingFrom(expected, read).length,
  missing: missingFrom(expected, read),
});

/**
 * Reads every project, thread, message, task and schedule that `source` lists. Answers what is
 * missing, and the content of the threads in `sample`, for a comparison and never for a report.
 * The threads of the sample stay subscribed, as in an app that shows them.
 */
export async function readAll(client, source, sample) {
  const { snapshot } = await first(
    client,
    "orchestration.subscribeShell",
    {},
    {
      find: snapshotOf,
      keep: true,
    },
  );
  const archived = await ask(client, "orchestration.getArchivedShellSnapshot");
  const listed = [
    ...snapshot.threads,
    ...(snapshot.archivedThreads ?? []),
    ...archived.threads,
  ].map(({ id }) => id);
  const contents = new Map();
  const unreadable = [];
  const messages = { source: 0, readable: 0, threadsWithLess: [] };
  for (const id of source.threads) {
    const expected = source.messages.get(id) ?? [];
    messages.source += expected.length;
    try {
      const projection = await ask(client, "orchestration.getThreadProjection", { threadId: id });
      const missing = missingFrom(
        expected,
        projection.messages.map((message) => message.id),
      ).length;
      messages.readable += expected.length - missing;
      if (missing > 0) messages.threadsWithLess.push({ id, missing });
      if (sample.has(id)) contents.set(id, projection);
    } catch (error) {
      unreadable.push({ id, error: nameOf(error) });
    }
  }
  for (const id of contents.keys()) {
    await first(
      client,
      "orchestration.subscribeThread",
      { threadId: id },
      {
        find: snapshotOf,
        keep: true,
      },
    );
  }
  const tasks = [];
  for (const project of new Set(source.tasks.map((task) => task.project))) {
    tasks.push(...(await readTasks(client, project)));
  }
  const schedules = await first(client, "scheduledTasks.subscribe", {});
  const lost = new Set(unreadable.map(({ id }) => id));
  return {
    contents,
    report: {
      projects: compared(
        source.projects,
        [...snapshot.projects, ...archived.projects].map(({ id }) => id),
      ),
      threads: {
        ...compared(
          source.threads,
          source.threads.filter((id) => !lost.has(id)),
        ),
        unreadable,
        notListed: missingFrom(source.threads, listed),
      },
      messages,
      tasks: compared(
        source.tasks.map(({ id }) => id),
        tasks,
      ),
      schedules: compared(
        source.schedules,
        schedules.tasks.map(({ id }) => id),
      ),
    },
  };
}

const isComplete = ({ source, readable }) => source === readable;
export const isAllThere = (report) =>
  [report.projects, report.threads, report.messages, report.tasks, report.schedules].every(
    isComplete,
  );

const digest = (value) =>
  NodeCrypto.createHash("sha256")
    .update(JSON.stringify(sorted(value)) ?? "")
    .digest("hex");

function sorted(value) {
  if (Array.isArray(value)) return value.map(sorted);
  if (value === null || typeof value !== "object") return value;
  return Object.fromEntries(
    Object.keys(value)
      .sort()
      .map((key) => [key, sorted(value[key])]),
  );
}

const isRecord = (value) => value !== null && typeof value === "object";

/**
 * Where two contents of one thread differ: the name of a list, the place in it and the name of a
 * field, all of the protocol. What lies deeper can have keys that a person or an agent chose.
 */
export function placesOf(one, other) {
  const places = [];
  const fields = (a, b) => [...new Set([...Object.keys(a), ...Object.keys(b)])].sort();
  for (const list of fields(one, other)) {
    const [a, b] = [one[list], other[list]];
    if (digest(a) === digest(b)) continue;
    if (!Array.isArray(a) || !Array.isArray(b)) {
      if (!isRecord(a) || !isRecord(b)) places.push(list);
      else {
        for (const field of fields(a, b)) {
          if (digest(a[field]) !== digest(b[field])) places.push(`${list}.${field}`);
        }
      }
      continue;
    }
    if (a.length !== b.length) places.push(`${list}: ${a.length} and ${b.length}`);
    for (let nth = 0; nth < Math.min(a.length, b.length); nth += 1) {
      if (digest(a[nth]) === digest(b[nth])) continue;
      if (!isRecord(a[nth]) || !isRecord(b[nth])) places.push(`${list}[${nth}]`);
      else {
        for (const field of fields(a[nth], b[nth])) {
          if (digest(a[nth][field]) !== digest(b[nth][field])) {
            places.push(`${list}[${nth}].${field}`);
          }
        }
      }
    }
  }
  return places.slice(0, 40);
}

/** The threads of the sample that the two servers do not show alike. */
export function differences(one, other) {
  return [...one].flatMap(([id, content]) => {
    if (!other.has(id)) return [{ id, places: ["not readable"] }];
    const places = placesOf(content, other.get(id));
    return places.length === 0 ? [] : [{ id, places }];
  });
}

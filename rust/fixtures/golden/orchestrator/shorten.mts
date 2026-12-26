// Writes what repeats shorter, in the ways that README.md lists. `recorded/fixture.rs` undoes them.
import { providers } from "./world.mts";

type Any = any;

const same = (left: Any, right: Any) => JSON.stringify(left) === JSON.stringify(right);
const isRecord = (value: Any) =>
  typeof value === "object" && value !== null && !Array.isArray(value);

/** `value` as `base` with changes, or `value` itself when that is not shorter. */
const against = (base: { sequence: number; payload: Any }, value: Any) => {
  const set = Object.fromEntries(
    Object.entries(value).filter(([field, cell]) => !same(cell, base.payload[field])),
  );
  const unset = Object.keys(base.payload).filter((field) => !(field in value));
  const short = {
    $event: base.sequence,
    ...(Object.keys(set).length === 0 ? {} : { set }),
    ...(unset.length === 0 ? {} : { unset }),
  };
  return JSON.stringify(short).length < JSON.stringify(value).length ? short : value;
};

/** Moves the cell that most rows have in a column to "*", for the columns that every row has. */
const shareCells = (rows: Record<string, Any>) => {
  const all = Object.values(rows);
  if (all.length < 2 || all.includes(null)) return rows;
  const shared = Object.keys(all[0]).flatMap((column) => {
    if (!all.every((row) => column in row)) return [];
    const cells = Map.groupBy(all, (row) => JSON.stringify(row[column]));
    const [most] = [...cells.values()].toSorted((left, right) => right.length - left.length);
    return most.length < 2 ? [] : [[column, most[0][column]]];
  });
  if (shared.length === 0) return rows;
  const cells = Object.fromEntries(shared);
  const own = (row: Any) =>
    Object.entries(row).filter(([column, cell]) => !(column in cells && same(cell, cells[column])));
  return {
    "*": cells,
    ...Object.fromEntries(
      Object.entries(rows).map(([key, row]) => [key, Object.fromEntries(own(row))]),
    ),
  };
};

export const shorten = (lines: ReadonlyArray<Any>): ReadonlyArray<Any> => {
  /** The newest event of each record, by the record's id, and of each event type. */
  const latest = new Map<string, { sequence: number; payload: Any }>();
  const shortenRow = (row: Any) =>
    row === null
      ? null
      : Object.fromEntries(
          Object.entries(row).map(([column, cell]: Any) => {
            const base = isRecord(cell) ? latest.get(cell.id) : undefined;
            return [column, base === undefined ? cell : against(base, cell)];
          }),
        );
  const shortenEvent = (row: Any) => {
    const payload = row.payload_json;
    const [short] = [latest.get(payload.id), latest.get(row.event_type)]
      .flatMap((base) => (base === undefined ? [] : [against(base, payload)]))
      .toSorted((left, right) => JSON.stringify(left).length - JSON.stringify(right).length);
    if (payload.id !== undefined) latest.set(payload.id, { sequence: row.sequence, payload });
    latest.set(row.event_type, { sequence: row.sequence, payload });
    if (short !== undefined) return { ...row, payload_json: short };
    const provider = providers.find(({ instanceId }) => instanceId === payload.providerInstanceId);
    if (payload.capabilities === undefined || !same(payload.capabilities, provider?.capabilities))
      return row;
    return { ...row, payload_json: { ...payload, capabilities: { $provider: true } } };
  };
  return lines.map(({ events: _written, ...line }) => {
    if (line.changes === undefined) return line;
    const { orchestration_events: events, ...tables } = line.changes;
    const mapRows = (rows: Any, change: (row: Any) => Any) =>
      shareCells(
        Object.fromEntries(
          Object.entries(rows)
            .toSorted(([left], [right]) => Number(left) - Number(right) || 0)
            .map(([key, row]) => [key, change(row)]),
        ),
      );
    return {
      ...line,
      changes: {
        ...(events === undefined ? {} : { orchestration_events: mapRows(events, shortenEvent) }),
        ...Object.fromEntries(
          Object.entries(tables).map(([table, rows]) => [table, mapRows(rows, shortenRow)]),
        ),
      },
    };
  });
};

/** Every string of a line, keys included. */
const strings = /"(?:[^"\\]|\\.)*"/g;

/** The text of the file. Its first line has the providers and the names of the "$0", "$1", …. */
export const toText = (lines: ReadonlyArray<Any>): string => {
  const written = new Map<string, number>();
  // Line 1 is the header, so the first of these is line 2.
  const text = lines.map((line, index) => {
    const whole = JSON.stringify(line);
    const first = written.get(whole);
    if (first !== undefined) return `{"$line":${first}}`;
    written.set(whole, index + 2);
    return whole;
  });
  const counts = new Map<string, number>();
  for (const line of text)
    for (const [name] of line.matchAll(strings)) counts.set(name, (counts.get(name) ?? 0) + 1);
  if ([...counts.keys()].some((name) => /^"\$\d+"$/.test(name)))
    throw new Error("a recorded string looks like the number of a name");
  const names = [...counts].flatMap(([name, count]) =>
    name.includes(":") && (name.length - 6) * (count - 1) > 200 ? [name] : [],
  );
  const short = new Map(names.map((name, index) => [name, `"$${index}"`]));
  return [
    `{"providers":${JSON.stringify(providers)},"names":[${names.join(",")}]}`,
    ...text.map((line) => line.replaceAll(strings, (name) => short.get(name) ?? name)),
    "",
  ].join("\n");
};

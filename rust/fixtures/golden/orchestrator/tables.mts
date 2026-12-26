// Reads the whole database as rows by table and key, and tells what one operation changed.
type Any = any;
export type Row = Record<string, Any>;
export type Tables = Map<string, Map<string, Row>>;

// The message search index is made by triggers from the messages compared here, and
// `orchestration_writes` already compares it.
const UNCOMPARED = "orchestration_v2_message_search*";

/** A text cell that holds a JSON object or array, as that value. */
const cellValue = (cell: Any) => {
  if (typeof cell !== "string" || !/^[[{]/.test(cell)) return cell;
  try {
    return JSON.parse(cell);
  } catch {
    return cell;
  }
};

export const makeReadTables = (Effect: Any, SqlClient: Any) =>
  Effect.gen(function* () {
    const sql = yield* SqlClient.SqlClient;
    const tables: Array<{ name: string; keys: Array<string> }> = [];
    for (const { name } of yield* sql.unsafe(
      `SELECT name FROM sqlite_schema
       WHERE type = 'table' AND name NOT GLOB '${UNCOMPARED}' ORDER BY name`,
    )) {
      const columns = yield* sql.unsafe(`SELECT name, pk FROM pragma_table_info('${name}')`);
      const keys = columns
        .filter(({ pk }: Any) => pk > 0)
        .toSorted((left: Any, right: Any) => left.pk - right.pk)
        .map((column: Any) => column.name);
      // `sqlite_sequence` has no key; its rows are named after their table.
      tables.push({ name, keys: keys.length > 0 ? keys : ["name"] });
    }
    return Effect.gen(function* () {
      const read: Tables = new Map();
      for (const { name, keys } of tables) {
        const rows = yield* sql.unsafe(`SELECT * FROM "${name}"`);
        read.set(
          name,
          new Map(
            rows
              .map((row: Row): [string, Row] => [
                keys.map((key) => String(row[key])).join(" / "),
                Object.fromEntries(
                  Object.entries(row).map(([column, cell]) => [column, cellValue(cell)]),
                ),
              ])
              .toSorted(([left]: [string, Row], [right]: [string, Row]) => (left < right ? -1 : 1)),
          ),
        );
      }
      return read;
    });
  });

const same = (left: Any, right: Any) => JSON.stringify(left) === JSON.stringify(right);

/**
 * What changed, by table and key: every cell that is not null of a new row, the changed cells of
 * an old one, and null for a deleted one.
 */
export const changesBetween = (before: Tables, after: Tables) => {
  const changes: Record<string, Record<string, Row | null>> = {};
  for (const [table, rows] of after) {
    const previous = before.get(table) ?? new Map<string, Row>();
    const changed: Record<string, Row | null> = {};
    for (const [key, row] of rows) {
      const old = previous.get(key);
      const cells = Object.entries(row).filter(([column, cell]) =>
        old === undefined ? cell !== null : !same(cell, old[column]),
      );
      if (cells.length > 0) changed[key] = Object.fromEntries(cells);
    }
    for (const key of previous.keys()) if (!rows.has(key)) changed[key] = null;
    if (Object.keys(changed).length > 0) changes[table] = changed;
  }
  return changes;
};

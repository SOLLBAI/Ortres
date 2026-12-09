export interface PinnedRow {
  readonly favorite: boolean;
}

/**
 * Splits rows into the Pinned section and the rest, keeping today's order in each. Unpinned rows
 * stay where they were; the caller wires pin changes back to `favorite`.
 */
export function partitionPinnedRows<T extends PinnedRow>(
  rows: ReadonlyArray<T>,
): { readonly pinned: T[]; readonly rest: T[] } {
  const pinned: T[] = [];
  const rest: T[] = [];
  for (const row of rows) {
    (row.favorite ? pinned : rest).push(row);
  }
  return { pinned, rest };
}

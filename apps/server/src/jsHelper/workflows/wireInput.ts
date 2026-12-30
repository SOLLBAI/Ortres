/**
 * `input` as ortresd can read it: without `undefined`, which would arrive as the `null` that
 * clears a field, and with half an emoji replaced as SQLite's UTF-8 replaces it.
 */
export function wireInput<A>(input: A): A {
  const convert = (value: unknown): unknown => {
    if (typeof value === "string") return value.toWellFormed();
    if (Array.isArray(value)) return value.map(convert);
    if (typeof value !== "object" || value === null) return value;
    return Object.fromEntries(
      Object.entries(value).flatMap(([key, item]) =>
        item === undefined ? [] : [[key, convert(item)]],
      ),
    );
  };
  return convert(input) as A;
}

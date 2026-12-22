// Builds encoded samples of a schema that together hold every optional field, every union member
// and every literal: a full value, then the full value with one part changed at a time, then the
// smallest value. A schema node used in several places varies only at the first one.
type Any = any;

export const makeSampler = (Schema: Any, Exit: Any, named: Record<string, Any>) => {
  const valid = (ast: Any, value: unknown) =>
    Exit.isSuccess(Schema.decodeUnknownExit(Schema.make(ast))(value));
  const strings = [
    "s1",
    "2026-02-03T04:05:06.789Z",
    "https://a.test/x",
    "image/png",
    "#ffffff",
    "0123456789abcdef0123456789abcdef01234567",
    "00000000-0000-4000-8000-000000000001",
    "data:image/png;base64,iVBORw0KGgo=",
    "s1.png",
    "/s1",
    "é Ünï “quoted” \n line",
  ];
  const numbers = [7, 1, 0, 0.5, 100, 1024];
  const unknowns = [{ b: [1, 2.5, null, "x"], "2": true, "1": "ordered" }, "text", null, 12];
  const pick = (ast: Any, key: string, candidates: ReadonlyArray<unknown>) => {
    if (key in named && valid(ast, named[key])) return [named[key]];
    const found = candidates.find((candidate) => valid(ast, candidate));
    if (found === undefined) throw new Error(`no sample for ${key} (${ast._tag})`);
    return [found];
  };
  const isUndefined = (ast: Any) => ast._tag === "Undefined";
  const isOptional = (ast: Any) =>
    ast.context?.isOptional === true || (ast._tag === "Union" && ast.types.some(isUndefined));

  const varied = new Map<Any, unknown>();
  const variants = (ast: Any, key: string, depth: number): Array<unknown> => {
    const shared = ast._tag === "Objects" || ast._tag === "Arrays" || ast._tag === "Union";
    if (shared && varied.has(ast)) {
      const first = varied.get(ast);
      return first === undefined ? [] : [first];
    }
    const values = expand(ast, key, depth);
    if (shared) varied.set(ast, values[0]);
    return values;
  };
  const expand = (ast: Any, key: string, depth: number): Array<unknown> => {
    switch (ast._tag) {
      case "String":
      case "TemplateLiteral":
        return pick(ast, key, strings);
      case "Number":
        return pick(ast, key, numbers);
      case "Boolean":
        return [true, false];
      case "Null":
        return [null];
      case "Undefined":
        return [];
      case "Unknown":
      case "Any":
        return depth > 4 ? pick(ast, key, unknowns) : unknowns.filter((value) => valid(ast, value));
      case "Literal":
        return [ast.literal];
      case "Suspend":
        return depth > 12 ? [] : variants(ast.thunk(), key, depth + 1);
      case "Declaration":
        return pick(ast, key, ["2026-02-03T04:05:06.789Z", ...strings, ...unknowns]);
      case "Union":
        return ast.types.flatMap((member: Any) => variants(member, key, depth));
      case "Arrays": {
        const elements = ast.elements.map((element: Any) => variants(element, key, depth + 1)[0]);
        const rest = ast.rest.flatMap((element: Any) => variants(element, key, depth + 1));
        const all = [...elements, ...rest.slice(0, 1)];
        const options = [
          all,
          ...rest.slice(1).map((value: unknown) => [...elements, value]),
          elements,
        ];
        const kept = options.filter((value) => valid(ast, value));
        return kept.length === 0 ? [all] : kept;
      }
      case "Objects": {
        const properties = ast.propertySignatures.map((property: Any) => ({
          name: String(property.name),
          optional: isOptional(property.type),
          values: variants(property.type, String(property.name), depth + 1),
        }));
        const full: Any = {};
        for (const { name, values } of properties) if (values.length > 0) full[name] = values[0];
        for (const index of ast.indexSignatures) {
          const value = variants(index.type, key, depth + 1)[0];
          const name = ["s1", "a.b", "/s1"].find((candidate) => valid(index.parameter, candidate));
          if (value !== undefined && name !== undefined) full[name] = value;
        }
        const smallest: Any = {};
        for (const { name, optional, values } of properties)
          if (!optional && values.length > 0) smallest[name] = values[0];
        return [
          full,
          ...properties.flatMap(({ name, values }: Any) =>
            values.slice(1).map((value: unknown) => ({ ...full, [name]: value })),
          ),
          ...(ast.indexSignatures.length > 0 || properties.some((p: Any) => p.optional)
            ? [smallest]
            : []),
        ];
      }
      default:
        throw new Error(`unsupported schema node ${ast._tag} at ${key}`);
    }
  };
  return (schema: Any): Array<Any> => {
    varied.clear();
    const seen = new Set<string>();
    return variants(schema.ast, "", 0).filter((value) => {
      const text = JSON.stringify(value);
      if (seen.has(text)) return false;
      seen.add(text);
      return true;
    });
  };
};

// Enough of GraphQL to answer GitHub's documents from plain objects: aliases, arguments, variables,
// fragments and @include/@skip. An object names its type in `__typename`; one without a type takes
// every fragment. A field held as a function is called with its arguments.
const TOKEN =
  /[\s,]+|#[^\n]*|("(?:[^"\\]|\\.)*"|\.\.\.|[A-Za-z_]\w*|-?\d+(?:\.\d+)?|[!$&()*:=@[\]{|}])/gy;

/** Interfaces and unions, whose fragments fit whatever they are spread on. */
const ABSTRACT = new Set(["IssueOrPullRequest", "Reactable", "StatusCheckRollupContext"]);

function parse(source) {
  const tokens = [...source.matchAll(TOKEN)].flatMap((match) => (match[1] ? [match[1]] : []));
  let at = 0;
  const peek = () => tokens[at];
  const next = () => tokens[at++];
  const accept = (token) => peek() === token && (at++, true);
  const expect = (token) => {
    if (!accept(token)) throw new Error(`Expected ${token}, found ${peek()}`);
  };
  const value = () => {
    const token = next();
    if (token === "$") {
      const name = next();
      return (variables) => variables[name];
    }
    if (token === "[") {
      const items = [];
      while (!accept("]")) items.push(value());
      return (variables) => items.map((item) => item(variables));
    }
    if (token === "{") {
      const fields = [];
      while (!accept("}")) {
        const name = next();
        expect(":");
        fields.push([name, value()]);
      }
      return (variables) => Object.fromEntries(fields.map(([name, of]) => [name, of(variables)]));
    }
    // An enum is its own name.
    const literal = /^["\d-]|^(?:true|false|null)$/.test(token) ? JSON.parse(token) : token;
    return () => literal;
  };
  const args = () => {
    const given = [];
    if (accept("(")) {
      while (!accept(")")) {
        const name = next();
        expect(":");
        given.push([name, value()]);
      }
    }
    return (variables) => Object.fromEntries(given.map(([name, of]) => [name, of(variables)]));
  };
  const directives = () => {
    const tests = [];
    while (accept("@")) {
      const name = next();
      const given = args();
      tests.push((variables) => (name === "skip") !== (given(variables).if === true));
    }
    return (variables) => tests.every((test) => test(variables));
  };
  const selections = () => {
    expect("{");
    const found = [];
    while (!accept("}")) {
      if (accept("...")) {
        if (peek() === "on" || peek() === "{" || peek() === "@") {
          const type = accept("on") ? next() : undefined;
          found.push({ kind: "inline", type, included: directives(), selections: selections() });
        } else found.push({ kind: "spread", name: next(), included: directives() });
        continue;
      }
      const first = next();
      const name = accept(":") ? next() : first;
      found.push({
        kind: "field",
        key: first,
        name,
        args: args(),
        included: directives(),
        selections: peek() === "{" ? selections() : undefined,
      });
    }
    return found;
  };
  const fragments = new Map();
  let operation;
  while (at < tokens.length) {
    if (accept("fragment")) {
      const name = next();
      expect("on");
      fragments.set(name, { type: next(), selections: selections() });
      continue;
    }
    while (peek() !== "{" && peek() !== "(") next();
    if (peek() === "(") while (!accept(")")) next();
    operation = selections();
  }
  return { operation, fragments };
}

/** `data` and `errors` as GitHub answers them; an error thrown by a field makes it null. */
export function execute(query, variables, root) {
  const { operation, fragments } = parse(query);
  const errors = [];
  const fits = (type, object) =>
    type === undefined ||
    object.__typename === undefined ||
    object.__typename === type ||
    ABSTRACT.has(type);
  const complete = (value, selections, path) => {
    if (value === null || value === undefined || selections === undefined) return value ?? null;
    if (Array.isArray(value))
      return value.map((item, index) => complete(item, selections, [...path, index]));
    const answer = {};
    select(value, selections, answer, path);
    return answer;
  };
  const select = (object, selections, answer, path) => {
    for (const selection of selections) {
      if (!selection.included(variables)) continue;
      if (selection.kind !== "field") {
        const fragment = selection.kind === "inline" ? selection : fragments.get(selection.name);
        if (fits(fragment.type, object)) select(object, fragment.selections, answer, path);
        continue;
      }
      const here = [...path, selection.key];
      const held = object[selection.name];
      if (held === undefined) throw new Error(`Nothing for ${here.join(".")} (${selection.name})`);
      let value;
      try {
        value = typeof held === "function" ? held(selection.args(variables)) : held;
      } catch (error) {
        errors.push({ type: error.type, path: here, message: error.message });
        value = null;
      }
      const completed = complete(value, selection.selections, here);
      const before = answer[selection.key];
      answer[selection.key] =
        before && typeof before === "object" && !Array.isArray(before)
          ? { ...before, ...completed }
          : completed;
    }
  };
  const data = {};
  select(root, operation, data, []);
  return errors.length === 0 ? { data } : { data, errors };
}

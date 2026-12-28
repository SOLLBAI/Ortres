use serde_json::{Map, Value};

use super::document::{Document, in_js_order};
use super::holds;
use super::shape::{Kind, Shape, array, is_closed, properties, required};

const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

#[derive(Clone, PartialEq)]
enum Key {
    Name(String),
    Index(usize),
}

impl Key {
    fn of<'v>(&self, value: &'v Value) -> Option<&'v Value> {
        match self {
            Self::Name(name) => value.as_object()?.get(name),
            Self::Index(index) => value.as_array()?.get(*index),
        }
    }
}

type Path = Vec<Key>;
type Problems = Vec<(Path, String)>;

/// What of `value` does not fit, one text for each problem.
pub(super) fn explain(document: &Document<'_>, value: &Value) -> Vec<String> {
    let mut problems = Vec::new();
    let shape = Shape::new(document, document.root);
    let explainer = Explainer { document };
    explainer.shape(&shape, value, &Vec::new(), &mut problems);
    let text = |(path, message): (Path, String)| {
        if path.is_empty() {
            return message;
        }
        let key = |key: &Key| match key {
            Key::Name(name) => format!("[{}]", Value::from(name.as_str())),
            Key::Index(index) => format!("[{index}]"),
        };
        let path: String = path.iter().map(key).collect();
        format!("{message}\n  at {path}")
    };
    problems.into_iter().map(text).collect()
}

/// Whether a literal passes the type and the primitive checks of a schema.
pub(super) fn fits_type(kind: Kind, schema: &Map<String, Value>, literal: &Value) -> bool {
    kind.is_type_of(literal) && primitive_problems(kind, schema, literal).is_empty()
}

/// `String(number)`.
fn js_number(number: f64) -> String {
    let size = number.abs();
    if size == 0.0 {
        return "0".to_owned();
    }
    if (1e-6..1e21).contains(&size) {
        return number.to_string();
    }
    let text = format!("{number:e}");
    match text.split_once('e') {
        Some((digits, power)) if !power.starts_with('-') => format!("{digits}e+{power}"),
        _ => text,
    }
}

fn literal_text(literal: &Value) -> String {
    match literal {
        Value::Number(number) => js_number(number.as_f64().unwrap_or_default()),
        other => other.to_string(),
    }
}

/// `===` between a literal of a schema and a value.
fn is_literal(literal: &Value, value: &Value) -> bool {
    match (literal, value) {
        (Value::Number(literal), Value::Number(value)) => literal.as_f64() == value.as_f64(),
        _ => literal == value,
    }
}

fn number(schema: &Map<String, Value>, key: &str) -> Option<f64> {
    schema.get(key)?.as_f64()
}

fn primitive_problems(kind: Kind, schema: &Map<String, Value>, value: &Value) -> Vec<String> {
    let mut problems = Vec::new();
    let mut check = |fits: bool, expected: String| {
        if !fits {
            problems.push(format!("Expected {expected}"));
        }
    };
    match (kind, value) {
        (Kind::String, Value::String(text)) => {
            let length = text.chars().count() as f64;
            if let Some(least) = number(schema, "minLength") {
                let expected = if least == 1.0 {
                    "a value with a length of at least 1".to_owned()
                } else {
                    format!("a string with at least {} code points", js_number(least))
                };
                check(length >= least, expected);
            }
            if let Some(most) = number(schema, "maxLength") {
                let expected = format!("a string with at most {} code points", js_number(most));
                check(length <= most, expected);
            }
        }
        (Kind::Number | Kind::Integer, Value::Number(given)) => {
            let given = given.as_f64().unwrap_or(f64::INFINITY);
            if kind == Kind::Integer {
                let is_safe = given.fract() == 0.0 && given.abs() <= MAX_SAFE_INTEGER;
                check(is_safe, "an integer".to_owned());
            }
            let mut bound = |key: &str, fits: fn(&f64, &f64) -> bool, words: &str| {
                if let Some(bound) = number(schema, key) {
                    let expected = format!("a value {words} {}", js_number(bound));
                    check(fits(&given, &bound), expected);
                }
            };
            bound("minimum", f64::ge, "greater than or equal to");
            bound("maximum", f64::le, "less than or equal to");
            bound("exclusiveMinimum", f64::gt, "greater than");
            bound("exclusiveMaximum", f64::lt, "less than");
            if let (Some(divisor), Some(argument)) =
                (number(schema, "multipleOf"), schema.get("multipleOf"))
            {
                let expected = format!("a value that is a multiple of {}", js_number(divisor));
                check(holds("multipleOf", argument, value), expected);
            }
        }
        _ => {}
    }
    problems
}

struct Explainer<'d, 'a> {
    document: &'d Document<'a>,
}

impl<'a> Explainer<'_, 'a> {
    fn schema(&self, schema: &'a Value, value: &Value, path: &Path, out: &mut Problems) {
        self.shape(&Shape::new(self.document, schema), value, path, out);
    }

    fn at(&self, schema: &'a Value, value: &Value, path: &Path, key: Key, out: &mut Problems) {
        self.schema(schema, value, &below(path, key), out);
    }

    fn shape(&self, shape: &Shape<'a>, value: &Value, path: &Path, out: &mut Problems) {
        let unexpected = || (path.clone(), format!("Expected {}", self.expected(shape)));
        match shape {
            Shape::Any => {}
            Shape::Never => out.push(unexpected()),
            Shape::Literal(literal) => {
                if !is_literal(literal, value) {
                    out.push(unexpected());
                }
            }
            Shape::Typed(kind, schema) => {
                if !kind.is_type_of(value) {
                    return out.push(unexpected());
                }
                match (kind, value) {
                    (Kind::Object, Value::Object(value)) => self.object(schema, value, path, out),
                    (Kind::Array, Value::Array(items)) => {
                        self.array(schema, value, items, path, out);
                    }
                    _ => {
                        let problems = primitive_problems(*kind, schema, value);
                        out.extend(problems.into_iter().map(|text| (path.clone(), text)));
                    }
                }
            }
            Shape::Named(_, body) => {
                if self.is_entered(body, value) {
                    self.shape(body, value, path, out);
                } else {
                    out.push(unexpected());
                }
            }
            Shape::All(parts) => {
                let mut found = Vec::new();
                for part in parts {
                    self.shape(part, value, path, &mut found);
                }
                let mut told = Problems::new();
                for problem in found {
                    if !told.contains(&problem) {
                        told.push(problem);
                    }
                }
                out.append(&mut told);
            }
            Shape::Union { members, one_of } => {
                let candidates = self.candidates(members, value);
                if candidates.is_empty() {
                    return out.push(unexpected());
                }
                let mut matches = 0;
                let mut found = Vec::new();
                for member in candidates {
                    let before = found.len();
                    self.shape(member, value, path, &mut found);
                    matches += usize::from(found.len() == before);
                }
                if matches == 0 {
                    out.append(&mut found);
                } else if *one_of && matches > 1 {
                    let message = "Expected exactly one member to match".to_owned();
                    out.push((path.clone(), message));
                }
            }
        }
    }

    fn object(
        &self,
        schema: &'a Map<String, Value>,
        value: &Map<String, Value>,
        path: &Path,
        out: &mut Problems,
    ) {
        let before = out.len();
        let own = properties(schema);
        let is_required = |name: &str| required(schema).any(|required| required == name);
        let own_names = own.into_iter().flat_map(Map::keys).map(String::as_str);
        let mut names: Vec<&str> = own_names.collect();
        for name in required(schema) {
            if !names.contains(&name) {
                names.push(name);
            }
        }
        let given = in_js_order(value.keys().map(String::as_str));
        let key = |name: &str| Key::Name(name.to_owned());
        let closed = is_closed(schema);
        if closed {
            let message = if names.is_empty() {
                "Expected never"
            } else {
                "Expected no excess property"
            };
            let excess = given.iter().filter(|name| !names.contains(name));
            out.extend(excess.map(|name| (below(path, key(name)), message.to_owned())));
        }
        let additional = schema.get("additionalProperties").filter(|_| !closed);
        for name in in_js_order(names.into_iter()) {
            match value.get(name) {
                Some(value) => {
                    let property = own.and_then(|own| own.get(name)).or(additional);
                    if let Some(property) = property {
                        self.at(property, value, path, key(name), out);
                    }
                }
                None if is_required(name) => {
                    out.push((below(path, key(name)), "Missing key".to_owned()));
                }
                None => {}
            }
        }
        // Effect's index signature checks the declared properties once more.
        if let Some(additional) = additional {
            for name in &given {
                if let Some(value) = value.get(*name) {
                    self.at(additional, value, path, key(name), out);
                }
            }
        }
        if out.len() > before {
            return;
        }
        let count = value.len() as f64;
        for (keyword, words, fits) in [
            (
                "minProperties",
                "at least",
                f64::ge as fn(&f64, &f64) -> bool,
            ),
            ("maxProperties", "at most", f64::le),
        ] {
            if let Some(bound) = number(schema, keyword).filter(|bound| !fits(&count, bound)) {
                let entries = if bound == 1.0 { "entry" } else { "entries" };
                let bound = js_number(bound);
                let message = format!("Expected a value with {words} {bound} {entries}");
                out.push((path.clone(), message));
            }
        }
        if let Some(names) = schema.get("propertyNames") {
            let shape = Shape::new(self.document, names);
            for name in given {
                let path = below(path, key(name));
                if self.takes(&shape, &Value::from("")) {
                    self.shape(&shape, &Value::from(name), &path, out);
                } else {
                    out.push((path, "Expected never".to_owned()));
                }
            }
        }
    }

    fn array(
        &self,
        schema: &'a Map<String, Value>,
        value: &Value,
        items: &[Value],
        path: &Path,
        out: &mut Problems,
    ) {
        let before = out.len();
        let elements = array(schema, "prefixItems");
        let least = number(schema, "minItems").unwrap_or_default();
        let most = number(schema, "maxItems");
        let is_tuple = schema.get("prefixItems").is_some_and(Value::is_array);
        for (index, element) in elements.iter().enumerate() {
            match items.get(index) {
                Some(item) => self.at(element, item, path, Key::Index(index), out),
                None if (index + 1) as f64 <= least => {
                    out.push((below(path, Key::Index(index)), "Missing key".to_owned()));
                }
                None => {}
            }
        }
        let rest = schema.get("items");
        let closed = rest == Some(&Value::Bool(false))
            || rest.is_none() && is_tuple && most == Some(elements.len() as f64);
        for (index, item) in items.iter().enumerate().skip(elements.len()) {
            if closed {
                let message = "Expected no excess property".to_owned();
                out.push((below(path, Key::Index(index)), message));
            } else if let Some(rest) = rest {
                self.at(rest, item, path, Key::Index(index), out);
            }
        }
        if out.len() > before {
            return;
        }
        let length = items.len() as f64;
        for (bound, words, fits) in [
            (Some(least), "at least", length >= least),
            (most, "at most", most.is_none_or(|most| length <= most)),
        ] {
            if let Some(bound) = bound.filter(|_| !fits) {
                let bound = js_number(bound);
                let message = format!("Expected a value with a length of {words} {bound}");
                out.push((path.clone(), message));
            }
        }
        if schema.get("uniqueItems") == Some(&Value::Bool(true))
            && !holds("uniqueItems", &Value::Bool(true), value)
        {
            out.push((
                path.clone(),
                "Expected an array with unique items".to_owned(),
            ));
        }
    }

    /// Whether a value has a type this schema takes.
    fn takes(&self, shape: &Shape<'a>, value: &Value) -> bool {
        match shape {
            Shape::Any => true,
            Shape::Never => false,
            Shape::Literal(literal) => {
                std::mem::discriminant(*literal) == std::mem::discriminant(value)
            }
            Shape::Typed(kind, _) => kind.is_type_of(value),
            Shape::Named(_, body) => self.takes(body, value),
            Shape::Union { members, .. } => members.iter().any(|member| self.takes(member, value)),
            Shape::All(parts) => parts.iter().all(|part| self.takes(part, value)),
        }
    }

    /// Whether Effect looks inside the value, rather than naming what it expected instead.
    fn is_entered(&self, shape: &Shape<'a>, value: &Value) -> bool {
        match shape {
            Shape::Literal(literal) => is_literal(literal, value),
            Shape::Union { members, .. } => !self.candidates(members, value).is_empty(),
            Shape::All(parts) => parts.iter().all(|part| self.is_entered(part, value)),
            other => self.takes(other, value),
        }
    }

    /// `getCandidateIndex`: the members of a union that a value is held against.
    fn candidates<'s>(&self, members: &'s [Shape<'a>], value: &Value) -> Vec<&'s Shape<'a>> {
        let is_candidate = |member: &&Shape<'a>| {
            if let Shape::Literal(literal) = member.body() {
                return is_literal(literal, value);
            }
            let tags = self.tags(member);
            if tags.is_empty() {
                return self.takes(member, value);
            }
            let given = tags
                .iter()
                .filter_map(|(key, tag)| Some((key.of(value)?, *tag)));
            let mut agrees = given.map(|(given, tag)| is_literal(tag, given)).peekable();
            agrees.peek().is_some() && agrees.all(|agrees| agrees)
        };
        members.iter().filter(is_candidate).collect()
    }

    /// `collectSentinels`: the required members of an object or a tuple that have one literal.
    fn tags(&self, shape: &Shape<'a>) -> Vec<(Key, &'a Value)> {
        match shape {
            Shape::Typed(Kind::Object | Kind::Array, _) => {
                let literals = self.literals(shape).into_iter();
                literals
                    .filter(|(_, _, optional)| !optional)
                    .map(|(key, literal, _)| (key, literal))
                    .collect()
            }
            Shape::Named(_, body) => self.tags(body),
            Shape::All(parts) => parts.iter().flat_map(|part| self.tags(part)).collect(),
            Shape::Union { members, .. } => {
                let mut members = members.iter().map(|member| self.tags(member));
                let mut common = members.next().unwrap_or_default();
                for tags in members {
                    common.retain(|(key, literal)| {
                        let same =
                            |(other, tag): &(Key, &Value)| other == key && is_literal(tag, literal);
                        tags.iter().any(same)
                    });
                }
                common
            }
            _ => vec![],
        }
    }

    /// The members of an object or a tuple that have one literal, and whether each is optional.
    /// `null` is a type of its own in Effect, not a literal.
    fn literals(&self, shape: &Shape<'a>) -> Vec<(Key, &'a Value, bool)> {
        let literal = |schema: &'a Value| match Shape::new(self.document, schema).body() {
            Shape::Literal(literal) if !literal.is_null() => Some(*literal),
            _ => None,
        };
        match shape {
            Shape::Typed(Kind::Object, schema) => {
                let own = properties(schema);
                let names = in_js_order(own.into_iter().flat_map(Map::keys).map(String::as_str));
                let literals = names.into_iter().filter_map(|name| {
                    let literal = literal(own?.get(name)?)?;
                    let optional = !required(schema).any(|required| required == name);
                    Some((Key::Name(name.to_owned()), literal, optional))
                });
                literals.collect()
            }
            Shape::Typed(Kind::Array, schema) => {
                let least = number(schema, "minItems").unwrap_or_default();
                let elements = array(schema, "prefixItems").iter().enumerate();
                let literals = elements.filter_map(|(index, element)| {
                    let optional = (index + 1) as f64 > least;
                    Some((Key::Index(index), literal(element)?, optional))
                });
                literals.collect()
            }
            _ => vec![],
        }
    }

    /// `getExpected`.
    fn expected(&self, shape: &Shape<'a>) -> String {
        match shape {
            Shape::Any => "JSON value".to_owned(),
            Shape::Never => "never".to_owned(),
            Shape::Literal(literal) => literal_text(literal),
            Shape::Typed(kind, _) => kind.name().to_owned(),
            Shape::Named(name, _) => name.clone(),
            Shape::All(parts) => parts
                .first()
                .map_or_else(String::new, |part| self.expected(part)),
            Shape::Union { members, .. } => {
                let mut texts: Vec<String> = Vec::new();
                for member in members {
                    let text = self.expected_member(member);
                    if !texts.contains(&text) {
                        texts.push(text);
                    }
                }
                if texts.is_empty() {
                    return "never".to_owned();
                }
                texts.join(" | ")
            }
        }
    }

    fn expected_member(&self, member: &Shape<'a>) -> String {
        let literals = self.literals(member.body());
        if literals.is_empty() {
            return self.expected(member);
        }
        let is_tuple = matches!(literals.first(), Some((Key::Index(_), ..)));
        let texts = literals.into_iter().map(|(key, literal, optional)| {
            let mark = if optional { "?" } else { "" };
            let literal = literal_text(literal);
            match key {
                Key::Name(name) => {
                    format!("readonly {}{mark}: {literal}", Value::from(name))
                }
                Key::Index(_) => format!("{literal}{mark}"),
            }
        });
        let texts = texts.collect::<Vec<_>>().join(", ");
        if is_tuple {
            format!("readonly [ {texts}, ... ]")
        } else {
            format!("{{ {texts}, ... }}")
        }
    }
}

fn below(path: &Path, key: Key) -> Path {
    let mut path = path.clone();
    path.push(key);
    path
}

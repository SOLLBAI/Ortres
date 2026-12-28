use std::collections::HashSet;

use serde_json::{Map, Value};

use super::document::Document;
use super::shape::{Kind, array, is_closed, is_never, kinds, properties};

/// Keywords `fromJsonSchemaDocument` has no equivalent of.
const REFUSED: [&str; 8] = [
    "$dynamicRef",
    "contains",
    "dependentRequired",
    "dependentSchemas",
    "not",
    "unevaluatedItems",
    "unevaluatedProperties",
    "if",
];

struct Import<'d, 'a> {
    document: &'d Document<'a>,
    /// Definitions already read, and those a reference named that are still to be.
    read: HashSet<String>,
    named: Vec<&'a str>,
}

/// Whether Node's import takes the schema. It differs in one way: Effect turns down an intersection
/// of overlapping unions, because it rewrites it as one union and cannot when the members overlap.
/// Nothing is rewritten here and every part is checked as written, so such a schema is usable.
/// Refusing it too would take Effect's whole merging of constraints, only to learn what it gives up on.
pub(super) fn usable(document: &Document<'_>) -> bool {
    let mut import = Import {
        document,
        read: HashSet::new(),
        named: Vec::new(),
    };
    let read = import.takes(document.root, true, false, &mut Vec::new());
    read && import.takes_named()
}

fn has_constraints(schema: &Map<String, Value>) -> bool {
    kinds(schema).is_some()
        || schema.contains_key("const")
        || schema.get("enum").is_some_and(Value::is_array)
}

fn is_structured(value: &Value) -> bool {
    value.is_object() || value.is_array()
}

impl<'a> Import<'_, 'a> {
    fn takes_named(&mut self) -> bool {
        while let Some(name) = self.named.pop() {
            if !self.takes_definition(name, &mut Vec::new())
                || self.is_circular(name, &mut Vec::new())
            {
                return false;
            }
        }
        true
    }

    fn takes_definition(&mut self, reference: &str, reading: &mut Vec<String>) -> bool {
        let Some(definition) = self.document.definition(reference) else {
            return false;
        };
        if reading.contains(&definition.key) {
            return false;
        }
        if !self.read.insert(definition.key.clone()) {
            return true;
        }
        reading.push(definition.key);
        let nested = definition.crosses_resource;
        let takes = self.takes(definition.schema, false, nested, reading);
        reading.pop();
        takes
    }

    /// Whether a definition is made of itself, without a property or an item in between.
    fn is_circular(&self, reference: &str, seen: &mut Vec<String>) -> bool {
        let Some(definition) = self.document.definition(reference) else {
            return false;
        };
        if seen.contains(&definition.key) {
            return true;
        }
        seen.push(definition.key);
        let circular = self.has_circular_part(definition.schema, seen);
        seen.pop();
        circular
    }

    fn has_circular_part(&self, schema: &Value, seen: &mut Vec<String>) -> bool {
        let Value::Object(schema) = schema else {
            return false;
        };
        let reference = schema.get("$ref").and_then(Value::as_str);
        reference.is_some_and(|name| self.is_circular(name, seen))
            || (["allOf", "anyOf", "oneOf"].iter())
                .flat_map(|key| array(schema, key))
                .any(|part| self.has_circular_part(part, seen))
    }

    fn takes(
        &mut self,
        schema: &'a Value,
        is_root: bool,
        nested: bool,
        reading: &mut Vec<String>,
    ) -> bool {
        if is_never(schema) {
            return true;
        }
        let Value::Object(schema) = schema else {
            return true;
        };
        let nested = nested || !is_root && schema.get("$id").is_some_and(Value::is_string);
        let is_refused = |key: &&str| {
            schema.contains_key(*key)
                && (*key != "if" || schema.contains_key("then") || schema.contains_key("else"))
        };
        if REFUSED.iter().any(is_refused) {
            return false;
        }
        for kind in kinds(schema).unwrap_or_default() {
            if !self.takes_type(kind, schema, nested, reading) {
                return false;
            }
        }
        if schema.get("const").is_some_and(is_structured)
            || array(schema, "enum").iter().any(is_structured)
        {
            return false;
        }
        if let Some(reference) = schema.get("$ref").and_then(Value::as_str) {
            if nested || self.document.definition(reference).is_none() {
                return false;
            }
            self.named.push(reference);
            if has_constraints(schema) && !self.takes_definition(reference, reading) {
                return false;
            }
        }
        (["allOf", "anyOf", "oneOf"].iter())
            .flat_map(|key| array(schema, key))
            .all(|part| self.takes(part, false, nested, reading))
    }

    fn takes_type(
        &mut self,
        kind: Kind,
        schema: &'a Map<String, Value>,
        nested: bool,
        reading: &mut Vec<String>,
    ) -> bool {
        match kind {
            // Effect turns every pattern down: one can block the server while it is matched.
            Kind::String => !schema.get("pattern").is_some_and(Value::is_string),
            Kind::Array => (array(schema, "prefixItems").iter())
                .chain(schema.get("items"))
                .all(|item| self.takes(item, false, nested, reading)),
            Kind::Object => {
                let patterns = schema.get("patternProperties").and_then(Value::as_object);
                if patterns.is_some_and(|patterns| !patterns.is_empty()) {
                    return false;
                }
                let own = properties(schema).into_iter().flat_map(Map::values);
                let additional = schema.get("additionalProperties");
                let names = schema.get("propertyNames");
                (own.clone().chain(additional).chain(names))
                    .all(|part| self.takes(part, false, nested, reading))
                    && (is_closed(schema)
                        || additional.is_none_or(|additional| {
                            own.clone().all(|own| is_covered(own, additional))
                        }))
            }
            Kind::Null | Kind::Number | Kind::Integer | Kind::Boolean => true,
        }
    }
}

#[derive(PartialEq)]
enum Part<'a> {
    Any,
    Reference(&'a str),
    /// A type, and whether nothing narrows it.
    Type(&'static str, bool),
}

fn parts(schema: &Value) -> Vec<Part<'_>> {
    if is_never(schema) {
        return vec![];
    }
    let Value::Object(schema) = schema else {
        return vec![Part::Any];
    };
    let literals = schema.get("const").into_iter();
    let literals: Vec<_> = literals.chain(array(schema, "enum")).collect();
    if !literals.is_empty() {
        let name = |literal: &Value| match literal {
            Value::Null => "null",
            Value::Bool(_) => "boolean",
            Value::Number(_) => "number",
            _ => "string",
        };
        let part = |literal| Part::Type(name(literal), false);
        return literals.into_iter().map(part).collect();
    }
    if let Some(kinds) = kinds(schema) {
        const NARROWING: [&str; 11] = [
            "minLength",
            "maxLength",
            "minimum",
            "maximum",
            "exclusiveMinimum",
            "exclusiveMaximum",
            "multipleOf",
            "$ref",
            "allOf",
            "anyOf",
            "oneOf",
        ];
        let is_plain = !NARROWING.iter().any(|key| schema.contains_key(*key));
        let part = |kind: Kind| Part::Type(kind.name(), is_plain && kind != Kind::Integer);
        return kinds.into_iter().map(part).collect();
    }
    if let Some(reference) = schema.get("$ref").and_then(Value::as_str) {
        return vec![Part::Reference(reference)];
    }
    match array(schema, "anyOf") {
        [] => vec![Part::Any],
        members => members.iter().flat_map(parts).collect(),
    }
}

/// `isCoveredBy`: an index signature also checks the declared properties, so Effect only takes one
/// that cannot narrow them.
fn is_covered(property: &Value, additional: &Value) -> bool {
    let covering = parts(additional);
    let covers = |part: &Part<'_>| {
        covering.iter().any(|covering| match (covering, part) {
            (Part::Any, _) => true,
            (Part::Type(name, true), Part::Type(own, _)) => {
                name == own && !matches!(*name, "object" | "array")
            }
            (Part::Reference(name), Part::Reference(own)) => name == own,
            _ => false,
        })
    };
    parts(property).iter().all(covers)
}

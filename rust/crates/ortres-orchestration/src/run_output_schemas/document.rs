use serde_json::{Map, Value};

/// A schema and the definitions its references name.
pub(super) struct Document<'a> {
    pub(super) root: &'a Value,
    definitions: Option<&'a Map<String, Value>>,
}

pub(super) struct Definition<'a> {
    /// The name Effect gives the definition: a pointer below one keeps its escaped tokens.
    pub(super) key: String,
    pub(super) schema: &'a Value,
    /// A schema with an `$id` lies between the definitions and the target.
    pub(super) crosses_resource: bool,
}

fn percent_decoded(text: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let Some((&first, after)) = rest.split_first() {
        if first == b'%' {
            let digits = std::str::from_utf8(after.get(..2)?).ok()?;
            bytes.push(u8::from_str_radix(digits, 16).ok()?);
            rest = after.get(2..)?;
        } else {
            bytes.push(first);
            rest = after;
        }
    }
    String::from_utf8(bytes).ok()
}

impl<'a> Document<'a> {
    pub(super) fn new(schema: &'a Value) -> Option<Self> {
        let definitions = schema.as_object()?.get("$defs").and_then(Value::as_object);
        Some(Self {
            root: schema,
            definitions,
        })
    }

    /// The target of `#/$defs/Name`, or of a pointer below it. Nothing else is a reference here.
    pub(super) fn definition(&self, reference: &str) -> Option<Definition<'a>> {
        let pointer = percent_decoded(reference.strip_prefix("#/$defs/")?)?;
        let mut tokens = pointer.split('/');
        let unescaped = |token: &str| token.replace("~1", "/").replace("~0", "~");
        let name = unescaped(tokens.next()?);
        let mut schema = self.definitions?.get(&name)?;
        let mut crosses_resource = false;
        let mut is_pointer = false;
        for token in tokens {
            is_pointer = true;
            crosses_resource |= schema.get("$id").is_some_and(Value::is_string);
            schema = match schema {
                Value::Object(map) => map.get(&unescaped(token))?,
                Value::Array(items) => items.get(token.parse::<usize>().ok()?)?,
                _ => return None,
            };
        }
        if is_pointer && !schema.is_object() && !schema.is_boolean() {
            return None;
        }
        Some(Definition {
            key: if is_pointer { pointer } else { name },
            schema,
            crosses_resource,
        })
    }
}

/// The order of an object's keys in JavaScript: array indexes first, by value.
pub(super) fn in_js_order<'k>(keys: impl Iterator<Item = &'k str>) -> Vec<&'k str> {
    let index = |key: &str| {
        let index = key.parse::<u32>().ok()?;
        (index != u32::MAX && index.to_string() == key).then_some(index)
    };
    let mut keys: Vec<_> = keys.collect();
    keys.sort_by_key(|key| index(key).map_or(u64::MAX, u64::from));
    keys
}

//! Port of `apps/server/src/inference/responsesNamespaceTools.ts`. Codex sends MCP tools as
//! Responses `namespace` tools, which servers that run function tools only reject. These are
//! flattened to `<namespace>__<name>` function tools on the way up, and calls to them are given
//! back their `namespace` on the way down, as the Responses API represents them.

use std::collections::{HashMap, HashSet};

use axum::body::Bytes;
use serde_json::{Map, Value, json};

use super::json_text::JsonText;

pub struct NamespacedName {
    pub namespace: String,
    pub name: String,
}

/// Flat name to the namespaced tool it stands for, for one request.
pub struct NamespaceNames(pub HashMap<String, NamespacedName>);

const SEPARATOR: &str = "__";
/// OpenAI's limit on function names; longer flat names keep a stable hash so history still maps.
const MAX_NAME_UNITS: usize = 64;
const HASH_DIGITS: usize = 8;

fn flat_name(namespace: &str, name: &str) -> String {
    let full = format!("{namespace}{SEPARATOR}{name}");
    let units: Vec<u16> = full.encode_utf16().collect();
    if units.len() <= MAX_NAME_UNITS {
        return full;
    }
    let hash = units.iter().fold(0x811c_9dc5_u32, |hash, unit| {
        (hash ^ u32::from(*unit)).wrapping_mul(0x0100_0193)
    });
    let kept = units.get(..MAX_NAME_UNITS - HASH_DIGITS - 1);
    let kept = String::from_utf16_lossy(kept.unwrap_or_default());
    format!("{kept}_{hash:08x}")
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key)?.as_str()
}

fn namespace_of(tool: &Value) -> Option<&str> {
    (text(tool, "type") == Some("namespace"))
        .then(|| text(tool, "name"))
        .flatten()
}

fn function_name(tool: &Value) -> Option<&str> {
    (text(tool, "type") == Some("function"))
        .then(|| text(tool, "name"))
        .flatten()
}

fn namespaced_call(item: &Value) -> Option<(&str, &str)> {
    if text(item, "type") != Some("function_call") {
        return None;
    }
    Some((text(item, "namespace")?, text(item, "name")?))
}

fn list<'a>(body: &'a Map<String, Value>, key: &str) -> &'a [Value] {
    let items = body.get(key).and_then(Value::as_array);
    items.map_or(&[], Vec::as_slice)
}

/// Changes `body` to the one to send instead. `None`, and `body` stays, when it has no namespaces,
/// or when a flat name would collide and the server should answer the original.
pub fn flatten_namespace_tools(body: &mut Map<String, Value>) -> Option<NamespaceNames> {
    let names = claim_names(list(body, "tools"), list(body, "input"))?;
    if let Some(Value::Array(tools)) = body.get_mut("tools") {
        *tools = std::mem::take(tools)
            .into_iter()
            .flat_map(flat_tools)
            .collect();
    }
    if let Some(Value::Array(input)) = body.get_mut("input") {
        input.iter_mut().for_each(flatten_call);
    }
    Some(names)
}

fn claim_names(tools: &[Value], input: &[Value]) -> Option<NamespaceNames> {
    let is_plain = |tool: &&Value| tool.is_object() && text(tool, "type") != Some("namespace");
    let taken: HashSet<&str> = (tools.iter().filter(is_plain))
        .filter_map(|tool| text(tool, "name"))
        .collect();
    let of_tools = tools.iter().flat_map(|tool| {
        let namespace = namespace_of(tool);
        let inner = tool["tools"].as_array().into_iter().flatten();
        inner.filter_map(move |inner| Some((namespace?, function_name(inner)?)))
    });
    let mut names: HashMap<String, NamespacedName> = HashMap::new();
    for (namespace, name) in of_tools.chain(input.iter().filter_map(namespaced_call)) {
        let flat = flat_name(namespace, name);
        let known = names.get(&flat);
        if taken.contains(flat.as_str())
            || known.is_some_and(|known| known.namespace != namespace || known.name != name)
        {
            return None;
        }
        let named = NamespacedName {
            namespace: namespace.to_owned(),
            name: name.to_owned(),
        };
        names.insert(flat, named);
    }
    (!names.is_empty()).then_some(NamespaceNames(names))
}

fn flat_tools(mut tool: Value) -> Vec<Value> {
    let Some(namespace) = namespace_of(&tool).map(str::to_owned) else {
        return vec![tool];
    };
    let Value::Array(mut inner) = tool["tools"].take() else {
        return Vec::new();
    };
    for tool in &mut inner {
        if let Some(name) = function_name(tool) {
            tool["name"] = json!(flat_name(&namespace, name));
        }
    }
    inner
}

fn flatten_call(item: &mut Value) {
    let Some(flat) = namespaced_call(item).map(|(namespace, name)| flat_name(namespace, name))
    else {
        return;
    };
    if let Some(item) = item.as_object_mut() {
        item.shift_remove("namespace");
        item.insert("name".to_owned(), json!(flat));
    }
}

impl NamespaceNames {
    fn give_back(&self, item: &mut Value) {
        let named = text(item, "name").and_then(|name| self.0.get(name));
        if let Some(named) = named {
            item["namespace"] = json!(named.namespace);
            item["name"] = json!(named.name);
        }
    }

    fn restore_call(&self, item: &mut Value) {
        if text(item, "type") == Some("function_call") {
            self.give_back(item);
        }
    }

    fn restore_output(&self, response: &mut Value) {
        if let Some(Value::Array(output)) = response.get_mut("output") {
            output.iter_mut().for_each(|item| self.restore_call(item));
        }
    }

    /// One SSE event or a whole non-streaming response, with its namespaced calls restored.
    fn restore_event(&self, event: &mut Value) {
        if event.get("output").is_some_and(Value::is_array) {
            return self.restore_output(event);
        }
        if let Some(item) = event.get_mut("item") {
            self.restore_call(item);
        }
        if let Some(response) = event.get_mut("response") {
            self.restore_output(response);
        }
        let kind = text(event, "type").unwrap_or_default();
        if kind.starts_with("response.function_call") {
            self.give_back(event);
        }
    }
}

/// Rewrites only SSE `data:` lines that mention a flattened namespace and passes every other byte
/// through. A line split across chunks is held until its newline arrives.
pub struct ResponseRestorer {
    names: NamespaceNames,
    markers: Vec<String>,
    streaming: bool,
    pending: Vec<u8>,
}

impl ResponseRestorer {
    pub fn new(names: NamespaceNames, streaming: bool) -> Self {
        let namespaces: HashSet<&str> = (names.0.values())
            .map(|named| named.namespace.as_str())
            .collect();
        let markers = namespaces.into_iter();
        let markers = markers.map(|namespace| format!("{namespace}{SEPARATOR}"));
        Self {
            markers: markers.collect(),
            names,
            streaming,
            pending: Vec::new(),
        }
    }

    fn mentions(&self, bytes: &[u8]) -> bool {
        self.markers.iter().any(|marker| {
            let marker = marker.as_bytes();
            bytes.windows(marker.len()).any(|window| window == marker)
        })
    }

    fn rewrite_json(&self, text: &str) -> Option<String> {
        let mut json = JsonText::parse(text)?;
        let mut event = json.value.take();
        self.names.restore_event(&mut event);
        json.stringify(&event)
    }

    fn rewrite_lines(&self, block: Vec<u8>) -> Bytes {
        if !self.mentions(&block) {
            return block.into();
        }
        let mut written = Vec::with_capacity(block.len());
        for line in block.split_inclusive(|byte| *byte == b'\n') {
            match self.rewrite_line(line) {
                Some(rewritten) => written.extend_from_slice(rewritten.as_bytes()),
                None => written.extend_from_slice(line),
            }
        }
        written.into()
    }

    fn rewrite_line(&self, line: &[u8]) -> Option<String> {
        if !line.starts_with(b"data:") || !self.mentions(line) {
            return None;
        }
        let line = String::from_utf8_lossy(line);
        let data = line.strip_prefix("data:")?;
        let data = data.strip_prefix(' ').unwrap_or(data);
        let prefix = line.strip_suffix(data)?;
        let json = data.strip_suffix('\n').unwrap_or(data);
        let json = json.strip_suffix('\r').unwrap_or(json);
        let tail = data.strip_prefix(json)?;
        Some(format!("{prefix}{}{tail}", self.rewrite_json(json)?))
    }

    /// What can be passed on. Empty while a line is not whole.
    pub fn push(&mut self, chunk: Bytes) -> Bytes {
        if !self.streaming {
            self.pending.extend_from_slice(&chunk);
            return Bytes::new();
        }
        let Some(end) = chunk.iter().rposition(|byte| *byte == b'\n') else {
            self.pending.extend_from_slice(&chunk);
            return Bytes::new();
        };
        let (whole, rest) = chunk.split_at(end + 1);
        let mut block = std::mem::replace(&mut self.pending, rest.to_vec());
        block.extend_from_slice(whole);
        self.rewrite_lines(block)
    }

    /// The bytes still held once the upstream body ends.
    pub fn flush(&mut self) -> Bytes {
        let rest = std::mem::take(&mut self.pending);
        if self.streaming {
            return self.rewrite_lines(rest);
        }
        let rewritten = self
            .mentions(&rest)
            .then(|| self.rewrite_json(&String::from_utf8_lossy(&rest)));
        match rewritten.flatten() {
            Some(json) => json.into(),
            None => rest.into(),
        }
    }
}

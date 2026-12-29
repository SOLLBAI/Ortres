//! `ClientServerSettingsPatch` and `ProviderInstanceMutation`
//! (`packages/contracts/src/settings.ts`, `providerInstance.ts`). A patch field takes the schema
//! of the settings field it changes, except where the TypeScript gives it its own.

use super::*;

/// The settings no patch holds.
const NOT_IN_PATCH: [&str; 4] = [
    "modelUsage",
    "previousWorktreesDirectories",
    "projectSettingsFolded",
    "usageModelFilter",
];

/// The settings only the server itself patches.
const NOT_IN_CLIENT_PATCH: [&str; 4] = [
    "defaultTheme",
    "defaultThemeSetAt",
    "defaultAppearance",
    "defaultAppearanceSetAt",
];

/// `schema` with each of its fields optional.
fn partial(schema: Schema) -> Schema {
    match schema {
        Schema::Struct(shape) => Schema::Struct(Struct {
            fields: shape
                .fields
                .into_iter()
                .map(|field| optional(field.name, field.schema))
                .collect(),
            ..shape
        }),
        other => other,
    }
}

/// The first member of a union: the current form, where the others read older ones.
fn current_form(schema: Schema) -> Schema {
    match schema {
        Schema::Union(mut members) if !members.is_empty() => members.swap_remove(0),
        other => other,
    }
}

fn with_field(schema: Schema, name: &str, field: Schema) -> Schema {
    match schema {
        Schema::Struct(mut shape) => {
            if let Some(slot) = shape.fields.iter_mut().find(|slot| slot.name == name) {
                slot.schema = field;
            }
            Schema::Struct(shape)
        }
        other => other,
    }
}

/// A record whose entries a null removes.
fn removable(schema: Schema) -> Schema {
    match schema {
        Schema::Record(key, item) => Schema::Record(key, Box::new(Schema::Nullable(item))),
        other => other,
    }
}

fn patch_field(name: &str, schema: Schema) -> Schema {
    match name {
        "favorites" | "providerModelPreferences" => match schema {
            Schema::Nullable(schema) => *schema,
            other => other,
        },
        "environmentIcon" | "worktreeSubmodules" => match schema {
            Schema::ForwardCompatibleNullable(schema) => Schema::Nullable(schema),
            other => other,
        },
        "defaultThreadEnvMode" => nullable(schema),
        "hiddenThreadTags" => array(text()),
        "storageCleanup" | "cloudSpeechCredentials" | "backgroundActivity" => partial(schema),
        "sourceControlWritingStyle" => partial(current_form(schema)),
        "textGenerationModelSelection" => match schema {
            Schema::ModelSelection(shape) => partial(Schema::Struct(shape)),
            other => other,
        },
        "worktreeCleanup" => partial_worktree_cleanup(),
        "projectSettingsOverrides" => record(
            non_empty(),
            nullable(with_field(
                project_settings_overrides(),
                "sourceControlWritingStyle",
                current_form(writing_style()),
            )),
        ),
        "secretProviders" => match schema {
            Schema::Record(key, item) => Schema::Record(
                key,
                Box::new(nullable(with_field(
                    *item,
                    "label",
                    Schema::Trimmed(|label| !label.is_empty() && !longer_than(label, 64)),
                ))),
            ),
            other => other,
        },
        "projectAgentBrowserAccessOverrides"
        | "projectAutoPullOverrides"
        | "usageLimitSources"
        | "inferenceServers"
        | "textGenerators"
        | "usagePriceOverrides"
        | "usageModelAliases" => removable(schema),
        _ => schema,
    }
}

fn partial_worktree_cleanup() -> Schema {
    let rules = partial(object(vec![
        keep_when(),
        required("worktreeAfterDays", retention_days(1)),
        required("worktreeSettledAfterDays", retention_days(0)),
        required("worktreeOnMerge", Schema::Boolean),
        required("worktreeOnDelete", Schema::Boolean),
        required("worktreeUnchanged", Schema::Boolean),
    ]));
    nullable(Schema::Union(vec![
        object(vec![required("mode", Schema::Literals(&["off"]))]),
        object(vec![
            required("mode", Schema::Literals(&["custom"])),
            required("rules", rules),
        ]),
    ]))
}

/// The patch fields that name a change rather than a setting.
fn changes() -> Vec<Field> {
    let favorite = |flag: &'static str| {
        array(object(vec![
            required("provider", slug()),
            required("model", non_empty()),
            required(flag, Schema::Boolean),
        ]))
    };
    let fields = server_settings().fields;
    let preferences = fields
        .into_iter()
        .filter(|field| matches!(field.name, "favorites" | "providerModelPreferences"))
        .map(|field| optional(field.name, patch_field(field.name, field.schema)))
        .collect();
    vec![
        optional("setModelFavorites", favorite("favorite")),
        optional("setModelsHidden", favorite("hidden")),
        optional(
            "setProviderModelOrder",
            object(vec![
                required("provider", slug()),
                required("modelOrder", array(trimmed())),
            ]),
        ),
        optional("migrateModelPreferences", object(preferences)),
        optional(
            "recordModelUsage",
            object(vec![
                required("provider", slug()),
                required("model", non_empty()),
                required("lastUsedAt", Schema::Number(|_| true)),
            ]),
        ),
        optional("resetModelUsage", Schema::Boolean),
    ]
}

fn patch_without(left_out: &[&str]) -> Schema {
    let settings = server_settings()
        .fields
        .into_iter()
        .filter(|field| !NOT_IN_PATCH.contains(&field.name) && !left_out.contains(&field.name))
        .map(|field| optional(field.name, patch_field(field.name, field.schema)));
    object(changes().into_iter().chain(settings).collect())
}

static PATCH: LazyLock<Schema> = LazyLock::new(|| patch_without(&NOT_IN_CLIENT_PATCH));
static SERVER_PATCH: LazyLock<Schema> = LazyLock::new(|| patch_without(&[]));

static INSTANCE_MUTATION: LazyLock<Schema> = LazyLock::new(|| {
    Schema::Union(vec![
        object(vec![
            required("operation", Schema::Literals(&["create", "upsert"])),
            required("instanceId", slug()),
            required("instance", provider_instance()),
        ]),
        object(vec![
            required("operation", Schema::Literals(&["remove"])),
            required("instanceId", slug()),
        ]),
    ])
});

/// `Schema.decode(ServerSettingsPatch)`, which drops the keys it does not know.
pub fn decode_server_patch(encoded: &Value) -> Option<Map<String, Value>> {
    match SERVER_PATCH.decode(encoded)? {
        Value::Object(patch) => Some(patch),
        _ => None,
    }
}

/// `Schema.decode(ClientServerSettingsPatch)`, and `None` too for a patch that holds a key this
/// build does not know: Node may know it, and would save it. Without Node such a key is dropped,
/// as Node drops one that it does not know.
pub fn decode_client_patch(encoded: &Value) -> Option<Map<String, Value>> {
    match decode_whole(&PATCH, encoded)? {
        Value::Object(patch) => Some(patch),
        _ => None,
    }
}

/// `Schema.decode(ProviderInstanceMutation)`, as strict as [`decode_client_patch`].
pub fn decode_instance_mutation(encoded: &Value) -> Option<Value> {
    decode_whole(&INSTANCE_MUTATION, encoded)
}

/// The names a patch may hold.
pub fn patch_fields() -> impl Iterator<Item = &'static str> {
    PATCH.fields().iter().map(|field| field.name)
}

fn decode_whole(schema: &Schema, encoded: &Value) -> Option<Value> {
    let decoded = schema.decode(encoded)?;
    if ortres_fs::collation::alone() {
        return Some(decoded);
    }
    keeps_every_key(encoded, &schema.encode(&decoded)?).then_some(decoded)
}

fn keeps_every_key(before: &Value, after: &Value) -> bool {
    match (before, after) {
        (Value::Object(before), Value::Object(after)) => before.iter().all(|(key, value)| {
            after
                .get(key)
                .is_some_and(|after| keeps_every_key(value, after))
        }),
        (Value::Array(before), Value::Array(after)) => {
            before.len() == after.len()
                && before
                    .iter()
                    .zip(after)
                    .all(|(before, after)| keeps_every_key(before, after))
        }
        (Value::Object(_) | Value::Array(_), _) => false,
        _ => true,
    }
}

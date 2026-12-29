//! Port of `apps/server/src/policy/policyTemplates.ts`.

use std::fmt::Write as _;

use ortres_shared::js_json;
use ortres_shared::managed_policy_file::run::{WINDOWS_POLICY_SUBKEY, windows_policy_group_path};
use serde_json::{Map, Value, json};

use crate::policy::managed_providers::known_driver_labels;

enum Element {
    Text {
        name: &'static str,
        label: &'static str,
        is_json: bool,
    },
    Enum {
        name: &'static str,
        label: &'static str,
        /// The value and the label of each.
        items: &'static [(&'static str, &'static str)],
        default_item: usize,
    },
    Checkbox {
        /// The key of its list. Without one it is a value of the policy key itself.
        list: Option<&'static str>,
        name: String,
        label: String,
        is_checked: bool,
    },
}

struct Policy {
    id: &'static str,
    title: &'static str,
    help: &'static str,
    /// Whether its Enabled and Disabled states are themselves the value.
    is_toggle: bool,
    elements: Vec<Element>,
}

const RUNTIME_MODES: [(&str, &str); 4] = [
    ("approval-required", "Supervised"),
    ("auto-accept-edits", "Auto-accept edits"),
    ("auto", "Auto"),
    ("full-access", "Full access"),
];
const UPDATES: [(&str, &str); 2] = [("auto", "Automatic"), ("off", "Off")];

const fn text(name: &'static str, label: &'static str) -> Element {
    Element::Text {
        name,
        label,
        is_json: false,
    }
}

const fn json_text(name: &'static str, label: &'static str) -> Element {
    Element::Text {
        name,
        label,
        is_json: true,
    }
}

fn client(name: &str, label: &str, is_checked: bool) -> Element {
    Element::Checkbox {
        list: Some("Clients"),
        name: name.to_owned(),
        label: label.to_owned(),
        is_checked,
    }
}

fn toggle(id: &'static str, title: &'static str, help: &'static str) -> Policy {
    Policy {
        id,
        title,
        help,
        is_toggle: true,
        elements: Vec::new(),
    }
}

fn policy(
    id: &'static str,
    title: &'static str,
    help: &'static str,
    elements: Vec<Element>,
) -> Policy {
    Policy {
        id,
        title,
        help,
        is_toggle: false,
        elements,
    }
}

fn policies() -> Vec<Policy> {
    let drivers = known_driver_labels().into_iter();
    let drivers = drivers.map(|known| Element::Checkbox {
        list: Some("AllowedDrivers"),
        is_checked: known.driver == "codex" || known.driver == "claudeAgent",
        name: known.driver,
        label: known.label,
    });
    vec![
        policy(
            "Organization",
            "Organization",
            "Required whenever any other Ortres policy is set: Ortres will not start with policies that do not name an organization.\n\nUsers see the name as \"Managed by <organization>\" beside every control the policy locks. The support URL is optional.",
            vec![
                text("Organization", "Organization name"),
                text("SupportUrl", "Support URL (optional)"),
            ],
        ),
        policy(
            "MaxRuntimeMode",
            "Broadest permission mode",
            "The broadest permission mode any thread may use, including threads agents and scheduled tasks start.\n\nA thread already above it cannot run another turn until someone lowers its mode. Under this limit, each provider's launch settings (binary path, launch arguments, environment variables) come only from the policy.\n\nDisabled or Not Configured: no restriction.",
            vec![Element::Enum {
                name: "MaxRuntimeMode",
                label: "Broadest permission mode",
                items: &RUNTIME_MODES,
                default_item: 1,
            }],
        ),
        policy(
            "Clients",
            "Allowed clients",
            "What may connect to Ortres on this machine.\n\nWithout Remote, Ortres only listens on this machine, does not create pairing links, signs out devices that paired earlier, and turns Ortres Connect off. Check at least one client.\n\nDisabled or Not Configured: no restriction.",
            vec![
                client("desktop", "Desktop app on this machine", true),
                client("local-browser", "A browser on this machine", true),
                client(
                    "remote",
                    "Remote: phones, other computers, app.t3.codes",
                    false,
                ),
            ],
        ),
        toggle(
            "Connect",
            "Allow Ortres Connect",
            "Disabled turns Ortres Connect off and unlinks this machine. Other remote access still follows Allowed clients.\n\nEnabled or Not Configured leaves Ortres Connect available.",
        ),
        toggle(
            "WebhookTasks",
            "Allow webhook tasks",
            "Disabled stops scheduled tasks from using webhook triggers. Existing webhook tasks are kept but do not run.",
        ),
        toggle(
            "BrowserCookieImport",
            "Allow importing browser cookies",
            "Disabled stops users from importing cookies from another browser into Ortres's browser.",
        ),
        toggle(
            "PreviewTunnel",
            "Allow the preview tunnel",
            "Disabled stops other devices from opening this machine's local servers through Ortres: no in-app browser tabs loaded on the device, no Open on this device, no port forwarding. Browser tabs still stream from this machine.",
        ),
        toggle(
            "WorktreeLayoutCommands",
            "Allow project worktree layout commands",
            "Disabled stops Ortres from running the worktreeLayout commands a project's t3.json declares, whether or not a user approved them. Such a project gets no new worktree threads; existing thread folders are restored and removed without the project's commands.",
        ),
        policy(
            "AllowedDrivers",
            "Allowed providers",
            "Only the checked providers may run. Threads on other providers stay, marked unavailable.\n\nDisabled or Not Configured: no restriction.",
            drivers.collect(),
        ),
        policy(
            "Updates",
            "Updates",
            "Off stops Ortres from checking for updates, for machines that receive Ortres through device management.\n\nA feed URL makes the desktop app update from your own mirror of the release feed instead of GitHub; it must be https. Unchecking nightly makes the nightly channel unavailable.\n\nDisabled or Not Configured: no restriction.",
            vec![
                Element::Enum {
                    name: "UpdatesMode",
                    label: "Updates",
                    items: &UPDATES,
                    default_item: 0,
                },
                text("UpdatesFeedUrl", "Feed URL (optional)"),
                Element::Checkbox {
                    list: None,
                    name: "AllowNightly".to_owned(),
                    label: "Allow the nightly channel".to_owned(),
                    is_checked: true,
                },
            ],
        ),
        policy(
            "Settings",
            "Managed settings (JSON)",
            "Defaults and locks for server settings, as the \"settings\" object of an Ortres policy. Each key is a setting path; each value is {\"value\": ..., \"locked\": true|false}.\n\nExample: {\"enableAgentBrowserAccess\": {\"value\": false, \"locked\": true}}\n\nRun \"t3 policy check\" on a policy file with the same object to validate it first.",
            vec![json_text("Settings", "Settings JSON")],
        ),
        policy(
            "ProviderInstances",
            "Provider settings (JSON)",
            "Fields set on every instance of a provider, as the \"limits.providers.instances\" object of an Ortres policy: environment variables, binaryPath, launchArgs.\n\nExample: {\"claudeAgent\": {\"locked\": true, \"environment\": [{\"name\": \"CLAUDE_CODE_USE_BEDROCK\", \"value\": \"1\"}]}}\n\nEvery user on the machine can read this value, so do not put credentials in it.",
            vec![json_text("ProviderInstances", "Provider settings JSON")],
        ),
    ]
}

fn escape_xml(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

impl Element {
    fn id(&self) -> String {
        match self {
            Self::Text { name, .. } | Self::Enum { name, .. } => (*name).to_owned(),
            Self::Checkbox { list, name, .. } => match list {
                Some(list) => format!("{list}_{name}"),
                None => name.clone(),
            },
        }
    }

    fn admx(&self) -> String {
        let id = self.id();
        match self {
            Self::Text { name, is_json, .. } => {
                let required = if *name == "Organization" {
                    " required=\"true\""
                } else {
                    ""
                };
                let length = if *is_json { " maxLength=\"32767\"" } else { "" };
                format!("<text id=\"{id}\" valueName=\"{name}\"{required}{length} />")
            }
            Self::Enum { name, items, .. } => {
                let mut lines = vec![format!(
                    "<enum id=\"{id}\" valueName=\"{name}\" required=\"true\">"
                )];
                lines.extend(items.iter().map(|(value, _)| {
                    format!("  <item displayName=\"$(string.{id}_{value})\"><value><string>{value}</string></value></item>")
                }));
                lines.push("</enum>".to_owned());
                lines.join("\n          ")
            }
            Self::Checkbox { list, name, .. } => {
                let key = list.map_or_else(String::new, |list| {
                    format!(" key=\"{WINDOWS_POLICY_SUBKEY}\\{list}\"")
                });
                let name = escape_xml(name);
                format!(
                    "<boolean id=\"{id}\"{key} valueName=\"{name}\"><trueValue><decimal value=\"1\" /></trueValue><falseValue><decimal value=\"0\" /></falseValue></boolean>"
                )
            }
        }
    }

    fn presentation(&self) -> String {
        let id = self.id();
        match self {
            Self::Text { label, .. } => {
                let label = escape_xml(label);
                format!("<textBox refId=\"{id}\"><label>{label}</label></textBox>")
            }
            Self::Enum {
                label,
                default_item,
                ..
            } => format!(
                "<dropdownList refId=\"{id}\" noSort=\"true\" defaultItem=\"{default_item}\">{}</dropdownList>",
                escape_xml(label)
            ),
            Self::Checkbox {
                label, is_checked, ..
            } => format!(
                "<checkBox refId=\"{id}\" defaultChecked=\"{is_checked}\">{}</checkBox>",
                escape_xml(label)
            ),
        }
    }
}

impl Policy {
    fn admx(&self) -> String {
        const STATES: &str = "\n      <enabledValue><decimal value=\"1\" /></enabledValue>\n      <disabledValue><decimal value=\"0\" /></disabledValue>";
        const COMMON: &str =
            "<parentCategory ref=\"T3Code\" />\n      <supportedOn ref=\"SUPPORTED_T3Code\" />";
        let id = self.id;
        let head = format!(
            "    <policy name=\"{id}\" class=\"Machine\" displayName=\"$(string.{id})\" explainText=\"$(string.{id}_Help)\" key=\"{WINDOWS_POLICY_SUBKEY}\""
        );
        if self.is_toggle {
            return format!("{head} valueName=\"{id}\">\n      {COMMON}{STATES}\n    </policy>");
        }
        let (value, states) = if windows_policy_group_path(id).is_some() {
            (format!(" valueName=\"{id}\""), STATES)
        } else {
            (String::new(), "")
        };
        let elements: Vec<_> = self.elements.iter().map(Element::admx).collect();
        let elements = elements.join("\n        ");
        format!(
            "{head}{value} presentation=\"$(presentation.{id})\">\n      {COMMON}{states}\n      <elements>\n        {elements}\n      </elements>\n    </policy>"
        )
    }
}

/// The language-neutral Group Policy template.
pub fn windows_admx() -> String {
    let policies: Vec<_> = policies().iter().map(Policy::admx).collect();
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<policyDefinitions xmlns:xsd="http://www.w3.org/2001/XMLSchema" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" revision="1.0" schemaVersion="1.0" xmlns="http://schemas.microsoft.com/GroupPolicy/2006/07/PolicyDefinitions">
  <policyNamespaces>
    <target prefix="t3code" namespace="T3Tools.Policies.T3Code" />
  </policyNamespaces>
  <resources minRequiredRevision="1.0" />
  <supportedOn>
    <definitions>
      <definition name="SUPPORTED_T3Code" displayName="$(string.SUPPORTED_T3Code)" />
    </definitions>
  </supportedOn>
  <categories>
    <category name="T3Code" displayName="$(string.T3Code)" />
  </categories>
  <policies>
{}
  </policies>
</policyDefinitions>
"#,
        policies.join("\n")
    )
}

/// The en-US strings and dialog layouts for [`windows_admx`].
pub fn windows_adml() -> String {
    let mut strings = String::new();
    let mut string = |id: &str, text: &str| {
        let text = escape_xml(text);
        let _ = writeln!(strings, "      <string id=\"{id}\">{text}</string>");
    };
    string("T3Code", "Ortres");
    string("SUPPORTED_T3Code", "Ortres with managed policy support");
    let mut presentations = Vec::new();
    for policy in policies() {
        let id = policy.id;
        string(id, policy.title);
        string(&format!("{id}_Help"), policy.help);
        for element in &policy.elements {
            if let Element::Enum { items, .. } = element {
                for (value, label) in *items {
                    string(&format!("{}_{value}", element.id()), label);
                }
            }
        }
        if !policy.is_toggle {
            let elements: Vec<_> = policy.elements.iter().map(Element::presentation).collect();
            presentations.push(format!(
                "      <presentation id=\"{id}\">\n        {}\n      </presentation>",
                elements.join("\n        ")
            ));
        }
    }
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<policyDefinitionResources xmlns:xsd="http://www.w3.org/2001/XMLSchema" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" revision="1.0" schemaVersion="1.0" xmlns="http://schemas.microsoft.com/GroupPolicy/2006/07/PolicyDefinitions">
  <displayName>Ortres</displayName>
  <description>Policies for Ortres</description>
  <resources>
    <stringTable>
{strings}    </stringTable>
    <presentationTable>
{}
    </presentationTable>
  </resources>
</policyDefinitionResources>
"#,
        presentations.join("\n")
    )
}

fn plist_value(value: &Value, indent: &str) -> String {
    let inner = format!("{indent}  ");
    match value {
        Value::String(text) => format!("{indent}<string>{}</string>", escape_xml(text)),
        Value::Bool(value) => format!("{indent}<{value} />"),
        Value::Number(number) => {
            let number = number.as_f64().unwrap_or_default();
            let kind = if number.fract() == 0.0 {
                "integer"
            } else {
                "real"
            };
            let number = js_json::number_text(number);
            format!("{indent}<{kind}>{number}</{kind}>")
        }
        Value::Array(items) => {
            let items: Vec<_> = items.iter().map(|item| plist_value(item, &inner)).collect();
            format!("{indent}<array>\n{}\n{indent}</array>", items.join("\n"))
        }
        Value::Object(entries) => {
            let entries: Vec<_> = entries
                .iter()
                .map(|(key, item)| {
                    let key = escape_xml(key);
                    format!("{inner}<key>{key}</key>\n{}", plist_value(item, &inner))
                })
                .collect();
            format!("{indent}<dict>\n{}\n{indent}</dict>", entries.join("\n"))
        }
        // `null_path` refused these.
        Value::Null => String::new(),
    }
}

/// Where `value` holds a `null`.
fn null_path(value: &Value) -> Option<Vec<String>> {
    let below = |key: String, item: &Value| {
        let mut path = null_path(item)?;
        path.insert(0, key);
        Some(path)
    };
    match value {
        Value::Null => Some(Vec::new()),
        Value::Array(items) => {
            let mut items = items.iter().enumerate();
            items.find_map(|(index, item)| below(index.to_string(), item))
        }
        Value::Object(entries) => {
            let mut entries = entries.iter();
            entries.find_map(|(key, item)| below(key.clone(), item))
        }
        _ => None,
    }
}

/// A device configuration profile that installs `document` for `com.t3tools.t3code`, or why
/// there can be none.
pub fn macos_profile(
    document: &Value,
    profile_id: &str,
    payload_id: &str,
) -> Result<String, String> {
    // A plist has no null, and a setting may be locked empty.
    if let Some(mut path) = null_path(document) {
        let is_setting = path.first().is_some_and(|first| first == "settings");
        if is_setting && path.last().is_some_and(|last| last == "value") {
            path.pop();
        }
        return Err(format!(
            "{} is null, which a configuration profile cannot hold; deploy this policy as a file.",
            path.join(".")
        ));
    }
    let organization = document["organization"].as_str().unwrap_or_default();
    let mut payload = Map::new();
    for (key, value) in [
        ("PayloadDisplayName", json!("Ortres policy")),
        (
            "PayloadIdentifier",
            json!(format!("com.t3tools.t3code.policy.{payload_id}")),
        ),
        ("PayloadType", json!("com.t3tools.t3code")),
        ("PayloadUUID", json!(payload_id)),
        ("PayloadVersion", json!(1)),
    ] {
        payload.insert(key.to_owned(), value);
    }
    for (key, value) in document.as_object().into_iter().flatten() {
        payload.insert(key.clone(), value.clone());
    }
    let profile = json!({
        "PayloadContent": [payload],
        "PayloadDescription": "Configures Ortres for every user on this Mac.",
        "PayloadDisplayName": format!("Ortres policy for {organization}"),
        "PayloadIdentifier": "com.t3tools.t3code.policy",
        "PayloadOrganization": organization,
        "PayloadScope": "System",
        "PayloadType": "Configuration",
        "PayloadUUID": profile_id,
        "PayloadVersion": 1,
    });
    Ok(format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
{}
</plist>
"#,
        plist_value(&profile, "")
    ))
}

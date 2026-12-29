//! Port of `apps/server/src/cli/environment.ts`. The links are in the database and the secret store
//! of a home, so these commands work on them whether or not its server runs.

use std::io::{ErrorKind, Read};
use std::path::Path;
use std::sync::{Arc, Mutex};

use futures::{FutureExt as _, StreamExt as _, future, stream};
use ortres_db::WritableDatabase;
use ortres_paths::expand_home_path;
use ortres_shared::js_json;
use ortres_shared::js_text::{is_js_space, js_trim};
use ortres_store::migrations::LATEST_MIGRATION_ID;
use serde_json::{Value, json};

use super::Failure;
use super::home::{Home, Host, refuse_managed_policy};
use super::parse::Invocation;
use super::spec::{
    Argument, BASE_DIR, Check, Command, DEV_URL, Flag, JSON, Kind, argument, command, flag, group,
};
use crate::auth_server_secret_store::ServerSecretStore;
use crate::environment::server_environment::make_identity;
use crate::owned_tables::now_millis;
use crate::peer::peer_links::{
    self, PeerLinkCreateInput, PeerLinkStatus, PeerLinksDependencies, PeerLinksService,
    SelfEnvironment, StoredPeerLink, peer_http_client,
};
use crate::peer::peer_mcp_client::{PeerLinkError, PeerLinkErrorReason, tokio_sleep};
use crate::peer::rpc::explanation;
use crate::process::node_child_process_spawner::NodeChildProcessSpawner;
use crate::process_runner;
use crate::server_environment_label::{
    ResolveServerEnvironmentLabelInput, resolve_server_environment_label,
};
use crate::without_node::settings::SettingsService;
use crate::without_node::work_answers::probe_failure;

const URL: Argument = Argument {
    required: false,
    ..argument(
        "url",
        Check::Any,
        "Where the other environment answers: its Ortres Connect, Tailscale, LAN or loopback address.",
    )
};
const ALTERNATE_URL: Flag = Flag {
    repeats: true,
    ..flag(
        "url",
        Kind::Text,
        "Another address for the same environment, tried after the first.",
    )
};
const PAIRING_CODE: Flag = flag(
    "pairing-code",
    Kind::Text,
    "A pairing code from the other environment (`t3 pair` there).",
);
const FROM: Flag = flag(
    "from",
    Kind::Text,
    "Link several environments: a file with one `<url> <pairing-code>` per line, or - for stdin. Environments already linked are left as they are.",
);
const ACCESS: Flag = flag(
    "access",
    Kind::Choice(&[
        "read-only",
        "approval-required",
        "auto-accept-edits",
        "auto",
        "full-access",
    ]),
    "What this environment's agents may do there: read-only, or the broadest runtime mode.",
);
const ENVIRONMENT_ID: Argument = argument(
    "environment-id",
    Check::Any,
    "The linked environment's id, from `t3 environment list`.",
);
const LINK: Command = command(
    "link",
    "Link another Ortres environment, so agents here can work there. It shows up there under Authorized clients in Settings → Sharing & access, where it can be revoked.",
    &[BASE_DIR, DEV_URL, ALTERNATE_URL, PAIRING_CODE, FROM, ACCESS],
    &[URL],
);
const LIST: Command = command(
    "list",
    "List linked environments and whether each answers now.",
    &[BASE_DIR, DEV_URL, JSON],
    &[],
);
const UNLINK: Command = command(
    "unlink",
    "Forget a linked environment here, and end its session there when that environment answers.",
    &[BASE_DIR, DEV_URL],
    &[ENVIRONMENT_ID],
);
pub const COMMAND: Command = group(
    "environment",
    "Link other Ortres environments, so agents here can work there.",
    &[LINK, LIST, UNLINK],
);

const DEFAULT_ACCESS: &str = "approval-required";
/// Pairings a batch opens at once, so a fleet is not signed in to all at the same moment.
const LINK_BATCH_CONCURRENCY: usize = 4;

/// What a command does, once its options make sense. No `Debug`, for the pairing codes.
enum Work {
    Link(PeerLinkCreateInput),
    LinkBatch { text: String, access: String },
    List { is_json: bool },
    Unlink(String),
}

/// What stdout shows. A batch shows it before it fails.
struct Report {
    stdout: String,
    failure: Option<Failure>,
}

impl From<String> for Report {
    fn from(stdout: String) -> Self {
        Self {
            stdout,
            failure: None,
        }
    }
}

pub async fn run(invocation: &Invocation, host: &Host) -> Result<(), Failure> {
    let work = read_work(invocation, host, &mut std::io::stdin())?;
    refuse_dev_server(invocation, host)?;
    refuse_managed_policy().await?;
    let home = Home::find(host, invocation.flag("base-dir"))?;
    home.make_folders().await?;
    let report = answer(work, host, &home).await?;
    println!("{}", report.stdout);
    report.failure.map_or(Ok(()), Err)
}

/// Only the Node server has a dev home.
fn refuse_dev_server(invocation: &Invocation, host: &Host) -> Result<(), Failure> {
    let variable = host.variable("VITE_DEV_SERVER_URL");
    if invocation.flag("dev-url").is_none() && variable.is_none_or(str::is_empty) {
        return Ok(());
    }
    Err(Failure::from(
        "Only the Node server works with a Vite dev server, so its linked environments are not here."
            .to_owned(),
    ))
}

fn read_work(invocation: &Invocation, host: &Host, stdin: &mut dyn Read) -> Result<Work, Failure> {
    match invocation.path[..] {
        ["environment", "list"] => {
            return Ok(Work::List {
                is_json: invocation.is_on("json"),
            });
        }
        ["environment", "unlink"] => return Ok(Work::Unlink(invocation.argument(0).to_owned())),
        _ => {}
    }
    let url = invocation.arguments.first();
    let pairing_code = invocation.flag("pairing-code");
    let alternate_urls = invocation.all("url");
    let access = invocation.flag("access").unwrap_or(DEFAULT_ACCESS);
    if let Some(from) = invocation.flag("from") {
        if url.is_some() || pairing_code.is_some() || !alternate_urls.is_empty() {
            return Err(Failure::from(
                "--from takes its addresses and pairing codes from the file.".to_owned(),
            ));
        }
        return Ok(Work::LinkBatch {
            text: read_batch(from, host, stdin)?,
            access: access.to_owned(),
        });
    }
    let Some((url, pairing_code)) = url.zip(pairing_code) else {
        return Err(Failure::from(
            "Give an address and --pairing-code, or --from <file>.".to_owned(),
        ));
    };
    Ok(Work::Link(PeerLinkCreateInput {
        alternate_urls: alternate_urls.to_vec(),
        ..pairing(url, pairing_code, access)
    }))
}

fn pairing(url: &str, pairing_code: &str, access: &str) -> PeerLinkCreateInput {
    PeerLinkCreateInput {
        url: url.to_owned(),
        alternate_urls: Vec::new(),
        pairing_code: pairing_code.to_owned(),
        access: access.to_owned(),
        expected_environment_id: None,
        expected_label: None,
    }
}

fn read_batch(from: &str, host: &Host, stdin: &mut dyn Read) -> Result<String, Failure> {
    let bytes = if from == "-" {
        let mut bytes = Vec::new();
        let read = stdin.read_to_end(&mut bytes);
        read.map_err(|error| format!("Could not read stdin: {error}"))?;
        bytes
    } else {
        let path = expand_home_path(from, &host.home_directory);
        std::fs::read(host.absolute(&path)).map_err(|error| {
            let kind = match error.kind() {
                ErrorKind::NotFound => "NotFound",
                ErrorKind::PermissionDenied => "PermissionDenied",
                _ => "Unknown",
            };
            format!("{kind}: FileSystem.readFile ({path})")
        })?
    };
    let text = String::from_utf8_lossy(&bytes);
    Ok(text.strip_prefix('\u{feff}').unwrap_or(&text).to_owned())
}

fn link_failure(error: PeerLinkError) -> Failure {
    Failure::from(error.message)
}

async fn answer(work: Work, host: &Host, home: &Home) -> Result<Report, Failure> {
    home.prepare_database().await?;
    let links = open_links(host, home, &work).await?;
    match work {
        Work::Link(input) => {
            let linked = links.link(&input).await.map_err(link_failure)?;
            Ok(Report::from(format!(
                "Linked {} ({}) with {} access, until {}.\n",
                linked.label,
                linked.environment_id,
                linked.access,
                expiry(&linked)
            )))
        }
        Work::LinkBatch { text, access } => link_batch(&links, &text, &access).await,
        Work::List { is_json } => {
            let listed = links.list().await.map_err(link_failure)?;
            let shown = if is_json {
                in_json(&listed)?
            } else {
                in_words(&listed)
            };
            Ok(Report::from(shown))
        }
        Work::Unlink(id) => {
            let unlinked = links.unlink(&id).await.map_err(link_failure)?;
            Ok(Report::from(if !unlinked.removed {
                format!("No linked environment {id}.\n")
            } else if unlinked.ended_there {
                format!("Forgot {id} and ended its session there.\n")
            } else {
                format!(
                    "Forgot {id}. It did not answer, so revoke it in that environment's Sharing & access to end its session there.\n"
                )
            }))
        }
    }
}

async fn open_links(host: &Host, home: &Home, work: &Work) -> Result<PeerLinksService, Failure> {
    let text = |error: &dyn std::fmt::Display| Failure::from(error.to_string());
    let database = WritableDatabase::open(&home.database(), LATEST_MIGRATION_ID);
    let database = database.map_err(|error| text(&error))?.into_connection();
    let secrets = ServerSecretStore::open(home.secrets_dir()).map_err(|error| text(&error))?;
    let settings = SettingsService::open(&home.state_dir, home.database())
        .map_err(|error| Failure::from(format!("{error:#}")))?;
    let identity = make_identity(&home.state_dir, &home.state_dir.join("environment-id"))
        .map_err(|_| "The id of this environment cannot be read.".to_owned())?;
    let own = SelfEnvironment {
        environment_id: identity.get_environment_id().to_owned(),
        // Only the other environment is shown it, and finding it can start a program.
        label: match work {
            Work::Link(_) | Work::LinkBatch { .. } => own_label(host).await,
            Work::List { .. } | Work::Unlink(_) => String::new(),
        },
    };
    let http = crate::fetch_client::direct_client();
    Ok(peer_links::make(PeerLinksDependencies {
        database: Arc::new(Mutex::new(database)),
        secrets: Arc::new(secrets),
        http_client: Arc::new(peer_http_client().map_err(|error| text(&error))?),
        environment: Arc::new(move || future::ready(own.clone()).boxed()),
        enabled: Arc::new(move || {
            let settings = settings.clone();
            async move {
                let settings = settings.get().await;
                settings.is_ok_and(|settings| settings["linkedEnvironmentsEnabled"] == true)
            }
            .boxed()
        }),
        now: Arc::new(now_millis),
        sleep: tokio_sleep(),
        explain: Arc::new(move |origin| {
            let failure = probe_failure(Arc::clone(&http), json!({ "origin": origin }));
            async move { explanation(&failure.await.ok()?) }.boxed()
        }),
    }))
}

/// The name of this machine.
async fn own_label(host: &Host) -> String {
    let process = host.process();
    let folder = host.working_directory.file_name();
    let runner = process_runner::make(
        Arc::new(NodeChildProcessSpawner::default()),
        &process.platform,
        process.environment.clone(),
        None,
    );
    let read_file = |path: &str| -> Result<String, String> {
        let bytes = std::fs::read(path).map_err(|error| error.to_string())?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    };
    let file_exists = |path: &str| {
        let exists = Path::new(path).try_exists();
        exists.map_err(|error| error.to_string())
    };
    resolve_server_environment_label(
        &ResolveServerEnvironmentLabelInput {
            cwd_base_name: folder.map_or_else(String::new, |name| {
                js_trim(&name.to_string_lossy()).to_owned()
            }),
        },
        &process.platform,
        &ortres_shared::host_process::hostname(),
        &process.environment,
        &file_exists,
        &read_file,
        &runner,
    )
    .await
}

fn expiry(link: &StoredPeerLink) -> String {
    crate::iso::format(link.expires_at as f64).unwrap_or_default()
}

fn in_words(links: &[(StoredPeerLink, PeerLinkStatus)]) -> String {
    if links.is_empty() {
        return "No linked environments.\n".to_owned();
    }
    let links = links.iter().map(|(link, status)| {
        let last_error = link.last_error.as_ref();
        format!(
            "{} ({})\n  {}, access {}, expires {}\n  {}{}",
            link.label,
            link.environment_id,
            status.as_str(),
            link.access,
            expiry(link),
            link.urls.join(", "),
            last_error.map_or_else(String::new, |error| format!("\n  last error: {error}"))
        )
    });
    format!("{}\n", links.collect::<Vec<_>>().join("\n\n"))
}

fn in_json(links: &[(StoredPeerLink, PeerLinkStatus)]) -> Result<String, Failure> {
    let links = links.iter().map(|(link, status)| {
        let mut link = link.encode();
        link["status"] = json!(status.as_str());
        link
    });
    let text = js_json::stringify(&Value::Array(links.collect()));
    Ok(format!("{}\n", text.map_err(|error| error.to_string())?))
}

/// A line of a batch. No `Debug`, for its pairing code.
struct Entry<'a> {
    line: usize,
    url: &'a str,
    /// `None` when the line is not an address and a code.
    pairing_code: Option<&'a str>,
}

impl Entry<'_> {
    /// The address's origin only, since a username, password, path or query in it may be a
    /// credential and stdout is kept in logs.
    fn name(&self) -> String {
        let url = reqwest::Url::parse(self.url).ok();
        url.filter(|url| matches!(url.scheme(), "https" | "http"))
            .map_or_else(
                || format!("line {}", self.line),
                |url| url.origin().ascii_serialization(),
            )
    }
}

/// One `<url> <pairing-code>` per line; blank lines and `#` comments are skipped.
fn parse_batch(text: &str) -> Vec<Entry<'_>> {
    let lines = text.split('\n').enumerate().filter_map(|(index, line)| {
        let line = js_trim(line);
        if line.is_empty() || line.starts_with('#') {
            return None;
        }
        let fields = line.split(is_js_space).filter(|field| !field.is_empty());
        let fields: Vec<_> = fields.collect();
        Some(Entry {
            line: index + 1,
            url: fields.first().copied().unwrap_or_default(),
            pairing_code: match fields[..] {
                [_, code] => Some(code),
                _ => None,
            },
        })
    });
    lines.collect()
}

/// `peerLinkFailureKind`, in the words of a report.
fn failure_kind(error: &PeerLinkError) -> &'static str {
    if error.answered_as.is_some() {
        return "wrong environment answered";
    }
    match error.reason {
        PeerLinkErrorReason::Unreachable | PeerLinkErrorReason::NotAT3Environment => "unreachable",
        PeerLinkErrorReason::PairingRejected => "code refused",
        _ => "failed",
    }
}

/// Whether the environment is linked now, and the line that says so. It never has the pairing code.
async fn link_entry(links: &PeerLinksService, entry: Entry<'_>, access: &str) -> (bool, String) {
    let Some(pairing_code) = entry.pairing_code else {
        let expected = "failed: expected `<url> <pairing-code>`";
        return (false, format!("line {}: {expected}", entry.line));
    };
    let name = entry.name();
    let input = pairing(entry.url, pairing_code, access);
    match links.link_unless_linked(&input).await {
        Ok((link, true)) => (
            true,
            format!(
                "{name}: already linked as {} ({}), left as it is",
                link.label, link.environment_id
            ),
        ),
        Ok((link, false)) => (
            true,
            format!(
                "{name}: linked {} ({}) with {} access",
                link.label, link.environment_id, link.access
            ),
        ),
        Err(error) => (
            false,
            format!("{name}: {}: {}", failure_kind(&error), error.message),
        ),
    }
}

async fn link_batch(links: &PeerLinksService, text: &str, access: &str) -> Result<Report, Failure> {
    let entries = parse_batch(text);
    if entries.is_empty() {
        return Err(Failure::from(
            "Nothing to link: expected lines of `<url> <pairing-code>`.".to_owned(),
        ));
    }
    let entries = entries.into_iter();
    let outcomes: Vec<(bool, String)> =
        stream::iter(entries.map(|entry| link_entry(links, entry, access)))
            .buffered(LINK_BATCH_CONCURRENCY)
            .collect()
            .await;
    let total = outcomes.len();
    let linked = outcomes.iter().filter(|(is_linked, _)| *is_linked).count();
    let lines: Vec<_> = outcomes.into_iter().map(|(_, line)| line).collect();
    let failed = total - linked;
    Ok(Report {
        stdout: format!("{}\n\n{linked} of {total} linked.\n", lines.join("\n")),
        failure: (failed > 0)
            .then(|| Failure::from(format!("{failed} of {total} environments were not linked."))),
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "environment_tests.rs"]
mod tests;

//! Port of `apps/server/src/provider/antigravityAuthSupport.ts` lines 335–749 (part 2): profile
//! preparation, the `agy acp` launch, and the sign-in links read from its stdout and stderr.

use std::collections::{HashMap, VecDeque};
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use futures::stream::BoxStream;
use futures::{Stream, StreamExt};
use ortres_shared::host_process;
use ortres_shared::js_text::{is_js_space, js_trim};
use ortres_shared::node_runtime::HostProcess;
use reqwest::Url;
use serde_json::{Map, Value};
use tokio::io::{AsyncRead, AsyncReadExt};

use super::{
    ANTIGRAVITY_AUTH_BROWSER_MARKER, ANTIGRAVITY_AUTH_STDOUT_PREFIX, ANTIGRAVITY_PERSONAL_AUTH,
    ANTIGRAVITY_SIGN_IN_REQUIRED_MESSAGE, ANTIGRAVITY_USER_CONFIG_FILES, AcpErrorSurface,
    AcpTransportError, AntigravityAuthConfig, AntigravityAuthorizationUrl, AntigravityProfile,
    AuthSupportTransportError, BROWSER_PREFLIGHT_URL, MAX_AUTHORIZATION_URL_LENGTH,
    MAX_BROWSER_HELPER_LINE_LENGTH, MAX_STDOUT_LINE_BYTES, antigravity_environment,
    antigravity_profile_settings, auth_support_error, decode_browser_helper_url,
    quote_browser_argument,
};
use crate::antigravity_skills::{
    antigravity_user_skill_directories, resolve_antigravity_user_home,
};
use crate::provider::antigravity_browser_helper;

/// `path.join` on this host.
fn join(base: &str, segments: &[&str]) -> String {
    let mut path = PathBuf::from(base);
    path.extend(segments);
    normalize(&path)
}

/// `path.resolve` on this host.
fn resolve(path: &Path) -> String {
    normalize(&std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf()))
}

fn normalize(path: &Path) -> String {
    let mut normal = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir
                if matches!(normal.components().next_back(), Some(Component::Normal(_))) =>
            {
                normal.pop();
            }
            Component::ParentDir if normal.has_root() => {}
            component => normal.push(component),
        }
    }
    normal.to_string_lossy().into_owned()
}

/// `path.dirname`.
fn dirname(path: &str) -> &Path {
    Path::new(path).parent().unwrap_or(Path::new("."))
}

fn utf16_length(value: &str) -> usize {
    value.encode_utf16().count()
}

/// `fs.readFileString`, `undefined` when it fails.
fn read_optional(file: &str) -> Option<String> {
    let bytes = std::fs::read(file).ok()?;
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
    Some(String::from_utf8_lossy(bytes).into_owned())
}

/// `decodeRuleCopies`: a JSON object whose values are all strings.
fn decode_rule_copies(text: Option<&str>) -> Option<Map<String, Value>> {
    let copies: Map<String, Value> = serde_json::from_str(text?).ok()?;
    copies.values().all(Value::is_string).then_some(copies)
}

/// `encodeRuleCopies`.
fn encode_rule_copies(copies: Map<String, Value>) -> String {
    Value::Object(copies).to_string()
}

/// `copyAntigravityUserConfigFiles`. Copies refresh each launch; the recorded copy keeps a file the
/// profile owns or edited untouched.
fn copy_antigravity_user_config_files(profile_directory: &str, user_home: &str) {
    let manifest_path = join(profile_directory, &[".t3-rule-copies.json"]);
    let mut copies =
        decode_rule_copies(read_optional(&manifest_path).as_deref()).unwrap_or_default();
    for segments in ANTIGRAVITY_USER_CONFIG_FILES {
        let link = join(profile_directory, segments);
        let target = join(&join(user_home, &[".gemini"]), segments);
        if let Err(error) = copy_user_config_file(&mut copies, &segments.join("/"), &link, &target)
        {
            eprintln!(
                "Antigravity user configuration is not copied into the profile. link={link} target={target} error={error}"
            );
        }
    }
    if let Err(error) = std::fs::write(&manifest_path, encode_rule_copies(copies)) {
        eprintln!("Antigravity rule copy record could not be written. error={error}");
    }
}

fn copy_user_config_file(
    copies: &mut Map<String, Value>,
    key: &str,
    link: &str,
    target: &str,
) -> std::io::Result<()> {
    let current = read_optional(link);
    if let Some(current) = current.as_deref()
        && !current.is_empty()
        && Some(current) != copies.get(key).and_then(Value::as_str)
    {
        copies.shift_remove(key);
        return Ok(());
    }
    let Some(source) = read_optional(target) else {
        if current.is_some() {
            std::fs::remove_file(link)?;
        }
        copies.shift_remove(key);
        return Ok(());
    };
    std::fs::create_dir_all(dirname(link))?;
    std::fs::write(link, &source)?;
    copies.insert(key.to_owned(), Value::String(source));
    Ok(())
}

#[derive(Clone, Copy)]
pub(crate) enum LinkType {
    Junction,
    Dir,
    File,
}

/// `linkAntigravityUserConfig`.
fn link_antigravity_user_config(profile_directory: &str, user_home: &str, platform: &str) {
    let user_gemini = join(user_home, &[".gemini"]);
    let windows = platform == "win32";
    let directory_type = if windows {
        LinkType::Junction
    } else {
        LinkType::Dir
    };
    let mut links: Vec<(String, String, LinkType)> =
        antigravity_user_skill_directories(profile_directory)
            .into_iter()
            .zip(antigravity_user_skill_directories(&user_gemini))
            .map(|(link, target)| (link, target, directory_type))
            .collect();
    links.push((
        join(profile_directory, &["config", "rules"]),
        join(&user_gemini, &["config", "rules"]),
        directory_type,
    ));
    // File symlinks need elevation or Developer Mode on Windows, so config files are copied there.
    if !windows {
        links.extend(ANTIGRAVITY_USER_CONFIG_FILES.iter().map(|segments| {
            (
                join(profile_directory, segments),
                join(&user_gemini, segments),
                LinkType::File,
            )
        }));
    }
    for (link, target, link_type) in links {
        if let Err(error) = link_user_config(&link, &target, link_type) {
            eprintln!(
                "Antigravity user configuration is not linked into the profile. link={link} target={target} error={error}"
            );
        }
    }
}

fn link_user_config(link: &str, target: &str, link_type: LinkType) -> std::io::Result<()> {
    // The harness creates these folders itself, and mkdir fails on a dangling link.
    if !Path::new(target).exists() {
        if std::fs::read_link(link).is_ok() {
            remove_link(link)?;
        }
        return Ok(());
    }
    match std::fs::read_link(link) {
        Ok(value) if resolve(&dirname(link).join(&value)) == target => return Ok(()),
        Ok(_) => remove_link(link)?,
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        // An empty folder or file is the harness's placeholder from a launch without the link
        // (the CLI writes a 0-byte mcp_config.json). rmdir refuses a non-empty folder.
        Err(error) => {
            let Ok(metadata) = std::fs::symlink_metadata(link) else {
                return Err(error);
            };
            if metadata.file_type().is_file() && metadata.len() == 0 {
                std::fs::remove_file(link)?;
            } else if std::fs::remove_dir(link).is_err() {
                return Err(error);
            }
        }
    }
    std::fs::create_dir_all(dirname(link))?;
    create_link(link, target, link_type).map_err(|cause| {
        std::io::Error::other(format!(
            "Could not link Antigravity user configuration at {link}. {cause}"
        ))
    })
}

/// Windows removes a link to a folder as a folder.
fn remove_link(link: &str) -> std::io::Result<()> {
    std::fs::remove_file(link).or_else(|error| {
        if cfg!(windows) {
            std::fs::remove_dir(link).map_err(|_| error)
        } else {
            Err(error)
        }
    })
}

#[cfg(unix)]
pub(crate) fn create_link(link: &str, target: &str, _link_type: LinkType) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

/// Stable Rust cannot create a junction, so `mklink` does.
#[cfg(windows)]
pub(crate) fn create_link(link: &str, target: &str, link_type: LinkType) -> std::io::Result<()> {
    use std::os::windows::process::CommandExt;
    match link_type {
        LinkType::Dir => std::os::windows::fs::symlink_dir(target, link),
        LinkType::File => std::os::windows::fs::symlink_file(target, link),
        LinkType::Junction => {
            let output = std::process::Command::new("cmd")
                .raw_arg(format!(r#"/d /c mklink /J "{link}" "{target}""#))
                .creation_flags(CREATE_NO_WINDOW)
                .output()?;
            if output.status.success() {
                Ok(())
            } else {
                Err(std::io::Error::other("mklink failed"))
            }
        }
    }
}

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// The command that checks the browser helper; its environment replaces the inherited one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserPreflightCommand {
    pub command: String,
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
}

/// Output kept up to a bound, as `collectUint8StreamText` returns it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CollectedText {
    pub bytes: Vec<u8>,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BrowserPreflightResult {
    pub stdout: CollectedText,
    pub stderr: CollectedText,
    pub exit_code: i32,
}

/// The `ChildProcessSpawner` part `prepareAntigravityProfile` uses.
pub type RunBrowserPreflightFn = Arc<
    dyn Fn(BrowserPreflightCommand) -> BoxFuture<'static, std::io::Result<BrowserPreflightResult>>
        + Send
        + Sync,
>;

/// The services `prepareAntigravityProfile` reads from its context.
#[derive(Clone)]
pub struct AntigravityProfileServices {
    pub host: HostProcess,
    pub home_directory: String,
    /// `fs.exists` for the CA bundle candidates.
    pub exists: Arc<dyn Fn(&str) -> bool + Send + Sync>,
    pub run_browser_preflight: RunBrowserPreflightFn,
    /// The clock the preflight timeout runs on.
    pub sleep: Arc<dyn Fn(Duration) -> futures::future::BoxFuture<'static, ()> + Send + Sync>,
}

impl AntigravityProfileServices {
    /// The services of the running process.
    pub fn current() -> Self {
        Self {
            host: HostProcess::current(),
            home_directory: host_process::home_directory(),
            exists: Arc::new(|path| Path::new(path).exists()),
            run_browser_preflight: Arc::new(|command| Box::pin(run_browser_preflight(command))),
            sleep: Arc::new(|duration| Box::pin(tokio::time::sleep(duration))),
        }
    }
}

const PREFLIGHT_MAX_BYTES: usize = 4_096;

async fn collect(stream: Option<impl AsyncRead + Unpin>) -> std::io::Result<CollectedText> {
    let mut collected = CollectedText::default();
    let Some(mut stream) = stream else {
        return Ok(collected);
    };
    let mut buffer = [0; 1024];
    loop {
        let read = stream.read(&mut buffer).await?;
        let Some(chunk) = buffer.get(..read).filter(|chunk| !chunk.is_empty()) else {
            return Ok(collected);
        };
        let kept = chunk.len().min(PREFLIGHT_MAX_BYTES - collected.bytes.len());
        collected.bytes.extend(chunk.iter().take(kept));
        collected.truncated |= kept < chunk.len();
    }
}

async fn run_browser_preflight(
    input: BrowserPreflightCommand,
) -> std::io::Result<BrowserPreflightResult> {
    let mut command = tokio::process::Command::new(&input.command);
    command
        .args(&input.args)
        .env_clear()
        .envs(&input.env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW);
    let mut child = command.spawn()?;
    let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
    let (stdout, stderr, status) =
        futures::try_join!(collect(stdout), collect(stderr), child.wait())?;
    Ok(BrowserPreflightResult {
        stdout,
        stderr,
        exit_code: status
            .code()
            .ok_or_else(|| std::io::Error::other("The browser helper was stopped by a signal."))?,
    })
}

/// The input of `prepareAntigravityProfile`.
#[derive(Debug, Clone, Default)]
pub struct PrepareAntigravityProfileInput {
    pub profile_directory: String,
    pub base_env: Option<HashMap<String, String>>,
    pub runtime_executable_path: Option<String>,
    pub platform: Option<String>,
    pub auth: Option<AntigravityAuthConfig>,
    pub user_home: Option<String>,
    pub temp_directory: Option<String>,
}

const BROWSER_PREFLIGHT_TIMEOUT: Duration = Duration::from_secs(30);

/// `prepareAntigravityProfile`.
pub async fn prepare_antigravity_profile(
    input: PrepareAntigravityProfileInput,
    services: &AntigravityProfileServices,
) -> Result<AntigravityProfile, AuthSupportTransportError> {
    let auth = input.auth.unwrap_or(ANTIGRAVITY_PERSONAL_AUTH);
    let platform = input
        .platform
        .unwrap_or_else(|| services.host.platform.clone());
    let windows = platform == "win32";
    let environment = input.base_env.as_ref();
    let base_env = environment.unwrap_or(&services.host.environment);
    let user_home = input.user_home.unwrap_or_else(|| {
        resolve_antigravity_user_home(&platform, base_env, &services.home_directory)
    });
    let runtime_executable_path = match input.runtime_executable_path {
        Some(path) => path,
        None => services.host.executable_path.clone(),
    };
    let helper_executable = if windows {
        runtime_executable_path.replace('\\', "/")
    } else {
        runtime_executable_path
    };
    let helper_args = vec![antigravity_browser_helper::ARGUMENT.to_owned()];
    let browser_command = std::iter::once(helper_executable.as_str())
        .chain(helper_args.iter().map(String::as_str))
        .chain(["%s"])
        .map(quote_browser_argument)
        .collect::<Vec<_>>()
        .join(" ");
    if browser_command.contains(if windows { ';' } else { ':' })
        || helper_executable.contains(['\r', '\n', '\0'])
        || helper_executable.contains("%s")
    {
        return Err(auth_support_error(
            "The T3 runtime path cannot be used to suppress Antigravity browser launches.",
        ));
    }

    let gemini_home = resolve(Path::new(&input.profile_directory));
    let acp_directory = join(&gemini_home, &["antigravity-acp"]);
    let temp_directory = input
        .temp_directory
        .unwrap_or_else(|| join(&acp_directory, &["tmp"]));
    // Bundled Python may look for certificates at paths absent on this distribution. Relative
    // paths would resolve differently when the agent runs in the project directory.
    let ca_bundle_path = [
        base_env
            .get("NIX_SSL_CERT_FILE")
            .map(String::as_str)
            .unwrap_or_default(),
        "/etc/ssl/certs/ca-bundle.crt",
        "/etc/ssl/certs/ca-certificates.crt",
        "/etc/pki/tls/certs/ca-bundle.crt",
        "/etc/ssl/cert.pem",
    ]
    .into_iter()
    .filter(|_| platform == "linux")
    .find(|candidate| {
        (candidate.starts_with('/') || Path::new(candidate).is_absolute())
            && (services.exists)(candidate)
    })
    .map(str::to_owned);
    let profile = AntigravityProfile {
        platform,
        token_path: join(&acp_directory, &["acp_token.json"]),
        gemini_home,
        acp_directory,
        temp_directory,
        browser_command,
        ca_bundle_path,
    };

    let preflight = (services.run_browser_preflight)(BrowserPreflightCommand {
        command: helper_executable,
        args: helper_args
            .into_iter()
            .chain([BROWSER_PREFLIGHT_URL.to_owned()])
            .collect(),
        env: antigravity_environment(&profile, base_env, &auth, None),
    });
    let expected = format!("{ANTIGRAVITY_AUTH_BROWSER_MARKER}\"{BROWSER_PREFLIGHT_URL}\"\n");
    let expired = (services.sleep)(BROWSER_PREFLIGHT_TIMEOUT);
    let result = tokio::select! {
        biased;
        result = preflight => result,
        () = expired => {
            return Err(auth_support_error(
                "Antigravity browser suppression verification timed out.",
            ));
        }
    };
    let verified = result.is_ok_and(|result| {
        result.exit_code == 0
            && result.stdout == CollectedText::default()
            && !result.stderr.truncated
            && result.stderr.bytes == expected.as_bytes()
    });
    if !verified {
        return Err(auth_support_error(
            "Antigravity browser suppression could not be verified.",
        ));
    }

    for directory in [
        &profile.gemini_home,
        &profile.acp_directory,
        &profile.temp_directory,
    ] {
        create_private_directory(directory).map_err(|_| {
            auth_support_error("The Antigravity profile directory could not be created.")
        })?;
        if !windows {
            make_private(directory).map_err(|_| {
                auth_support_error(
                    "The Antigravity profile directory permissions could not be set.",
                )
            })?;
        }
    }
    std::fs::write(
        join(&profile.acp_directory, &["settings.json"]),
        antigravity_profile_settings(&auth),
    )
    .map_err(|_| auth_support_error("The Antigravity profile settings could not be written."))?;
    link_antigravity_user_config(&profile.gemini_home, &user_home, &profile.platform);
    if windows {
        copy_antigravity_user_config_files(&profile.gemini_home, &user_home);
    }
    Ok(profile)
}

fn create_private_directory(directory: &str) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(directory)
}

#[cfg(unix)]
fn make_private(directory: &str) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700))
}

/// `chmod` on a Windows folder changes nothing, but still fails for a missing one.
#[cfg(not(unix))]
fn make_private(directory: &str) -> std::io::Result<()> {
    std::fs::metadata(directory).map(|_| ())
}

/// `AcpSessionRuntime.AcpSpawnInput`, which has no Rust port yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpSpawnInput {
    pub command: String,
    pub args: Vec<String>,
    pub cwd: String,
    pub env: HashMap<String, String>,
    pub extend_env: bool,
}

/// The input of `buildAntigravityAcpSpawnInput`.
pub struct AntigravityAcpSpawnOptions<'a> {
    /// `installation.executablePath`.
    pub executable_path: &'a str,
    pub profile: &'a AntigravityProfile,
    pub cwd: &'a str,
    pub base_env: Option<&'a HashMap<String, String>>,
    pub auth: Option<&'a AntigravityAuthConfig>,
    pub runtime_temp_directory: Option<&'a str>,
}

/// `buildAntigravityAcpSpawnInput`.
pub fn build_antigravity_acp_spawn_input(input: &AntigravityAcpSpawnOptions<'_>) -> AcpSpawnInput {
    let own_env = if input.base_env.is_none() {
        HostProcess::current().environment
    } else {
        HashMap::new()
    };
    AcpSpawnInput {
        command: input.executable_path.to_owned(),
        args: [
            "acp",
            "--disable-telemetry",
            "--gemini-dir",
            &input.profile.gemini_home,
            "--app-data-dir",
            // The CLI joins this beneath gemini-dir, including when the value is absolute.
            "antigravity-acp",
        ]
        .map(str::to_owned)
        .to_vec(),
        cwd: input.cwd.to_owned(),
        env: antigravity_environment(
            input.profile,
            input.base_env.unwrap_or(&own_env),
            input.auth.unwrap_or(&ANTIGRAVITY_PERSONAL_AUTH),
            input.runtime_temp_directory,
        ),
        extend_env: false,
    }
}

/// `ANTIGRAVITY_CODE_REDIRECT_URI`: where `agy acp --login` sends Google; the page shows a code the
/// user pastes back.
pub const ANTIGRAVITY_CODE_REDIRECT_URI: &str = "https://antigravity.google/oauth-callback";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AntigravityAuthorizationKind {
    #[default]
    Loopback,
    Code,
}

fn query_values(url: &Url, name: &str) -> Vec<String> {
    url.query_pairs()
        .filter(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
        .collect()
}

/// The parameter's value when it appears exactly once.
fn only_query_value(url: &Url, name: &str) -> Option<String> {
    let mut values = query_values(url, name);
    if values.len() == 1 {
        values.pop()
    } else {
        None
    }
}

fn has_credentials(url: &Url) -> bool {
    !url.username().is_empty() || url.password().is_some_and(|password| !password.is_empty())
}

/// `/^http:\/\/127\.0\.0\.1:[1-9][0-9]{0,4}\/$/`.
fn is_loopback_redirect(redirect_uri: &str) -> bool {
    redirect_uri
        .strip_prefix("http://127.0.0.1:")
        .and_then(|rest| rest.strip_suffix('/'))
        .is_some_and(|port| {
            (1..=5).contains(&port.len())
                && !port.starts_with('0')
                && port.bytes().all(|byte| byte.is_ascii_digit())
        })
}

fn read_authorization_url(
    authorization_url: &str,
    kind: AntigravityAuthorizationKind,
) -> Option<AntigravityAuthorizationUrl> {
    if utf16_length(authorization_url) > MAX_AUTHORIZATION_URL_LENGTH
        || authorization_url.contains(is_js_space)
    {
        return None;
    }
    let url = Url::parse(authorization_url).ok()?;
    let state = only_query_value(&url, "state")?;
    let redirect_uri = only_query_value(&url, "redirect_uri")?;
    let loopback = kind == AntigravityAuthorizationKind::Loopback;
    let path = if loopback {
        "/o/oauth2/v2/auth"
    } else {
        "/o/oauth2/auth"
    };
    let valid = url.origin().ascii_serialization() == "https://accounts.google.com"
        && url.path() == path
        && !has_credentials(&url)
        && url.fragment().unwrap_or_default().is_empty()
        && only_query_value(&url, "response_type").as_deref() == Some("code")
        && !state.is_empty()
        && utf16_length(&state) <= 512
        && !state.contains(is_js_space);
    if !valid {
        return None;
    }
    if loopback {
        if !is_loopback_redirect(&redirect_uri) || Url::parse(&redirect_uri).ok()?.port()? < 1_024 {
            return None;
        }
    } else if redirect_uri != ANTIGRAVITY_CODE_REDIRECT_URI {
        return None;
    }
    Some(AntigravityAuthorizationUrl {
        authorization_url: authorization_url.to_owned(),
        redirect_uri,
        state,
    })
}

/// `parseAntigravityAuthorizationUrl`.
pub fn parse_antigravity_authorization_url(
    authorization_url: &str,
    kind: AntigravityAuthorizationKind,
) -> Result<AntigravityAuthorizationUrl, AuthSupportTransportError> {
    read_authorization_url(authorization_url, kind)
        .ok_or_else(|| auth_support_error("Antigravity returned an invalid Google sign-in URL."))
}

/// `antigravityLoginResponse`: what `agy acp --login` reads after its link: the code the
/// Antigravity page shows, or that page's URL, which must answer this sign-in. `None` for anything
/// else, including any line break.
pub fn antigravity_login_response(
    pending: &AntigravityAuthorizationUrl,
    response: &str,
) -> Option<String> {
    let value = js_trim(response);
    let is_code = (1..=2_048).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_./~-".contains(&byte));
    if is_code {
        return Some(value.to_owned());
    }
    if utf16_length(value) > MAX_AUTHORIZATION_URL_LENGTH || value.contains(is_js_space) {
        return None;
    }
    let url = Url::parse(value).ok()?;
    let page = format!("{}{}", url.origin().ascii_serialization(), url.path());
    (page == pending.redirect_uri
        && !has_credentials(&url)
        && only_query_value(&url, "state").as_ref() == Some(&pending.state)
        && only_query_value(&url, "code").is_some_and(|code| !code.is_empty()))
    .then(|| value.to_owned())
}

/// `onAuthorizationUrl`.
pub type OnAuthorizationUrlFn =
    Arc<dyn Fn(String) -> BoxFuture<'static, Result<(), AcpErrorSurface>> + Send + Sync>;

fn acp_error(error: AuthSupportTransportError) -> AcpErrorSurface {
    AcpErrorSurface::Transport(AcpTransportError {
        detail: error.detail,
    })
}

/// Hands the link to the flow owner; without one, a sign-in is required.
async fn forward_authorization_url(
    on_authorization_url: Option<&OnAuthorizationUrlFn>,
    authorization_url: String,
) -> Result<(), AcpErrorSurface> {
    match on_authorization_url {
        Some(on_authorization_url) => on_authorization_url(authorization_url).await,
        None => Err(acp_error(auth_support_error(
            ANTIGRAVITY_SIGN_IN_REQUIRED_MESSAGE,
        ))),
    }
}

/// `None` when the line was a sign-in link rather than protocol data.
async fn handle_stdout_line(
    on_authorization_url: Option<&OnAuthorizationUrlFn>,
    line: Vec<u8>,
) -> Result<Option<Vec<u8>>, AcpErrorSurface> {
    let Some(link) = line.strip_prefix(ANTIGRAVITY_AUTH_STDOUT_PREFIX.as_bytes()) else {
        return Ok(Some(line));
    };
    let link = String::from_utf8_lossy(link);
    let link = link
        .strip_suffix('\n')
        .map(|link| link.strip_suffix('\r').unwrap_or(link))
        .unwrap_or(&link);
    let request = parse_antigravity_authorization_url(link, AntigravityAuthorizationKind::Loopback)
        .map_err(acp_error)?;
    forward_authorization_url(on_authorization_url, request.authorization_url).await?;
    Ok(None)
}

#[derive(Default)]
struct StdoutLines {
    pending: Vec<u8>,
    lines: VecDeque<Vec<u8>>,
    ended: bool,
}

impl StdoutLines {
    fn push(&mut self, chunk: &[u8]) -> Result<(), AcpErrorSurface> {
        for part in chunk.split_inclusive(|byte| *byte == b'\n') {
            if self.pending.len() + part.len() > MAX_STDOUT_LINE_BYTES {
                return Err(acp_error(auth_support_error(
                    "Antigravity sent a protocol line that is too large.",
                )));
            }
            self.pending.extend_from_slice(part);
            if part.ends_with(b"\n") {
                self.lines.push_back(std::mem::take(&mut self.pending));
            }
        }
        Ok(())
    }

    fn end(&mut self) {
        self.ended = true;
        if !self.pending.is_empty() {
            self.lines.push_back(std::mem::take(&mut self.pending));
        }
    }
}

/// `makeAntigravityStdoutTransform`: takes the sign-in links out of the agent's stdout. An error of
/// `stdout` itself passes through unchanged.
pub fn make_antigravity_stdout_transform<S, E>(
    on_authorization_url: Option<OnAuthorizationUrlFn>,
) -> impl Fn(S) -> BoxStream<'static, Result<Vec<u8>, E>>
where
    S: Stream<Item = Result<Vec<u8>, E>> + Send + Unpin + 'static,
    E: From<AcpErrorSurface> + Send + 'static,
{
    move |stdout| {
        let on_authorization_url = on_authorization_url.clone();
        let state = (stdout, StdoutLines::default(), on_authorization_url);
        futures::stream::try_unfold(state, |(mut stdout, mut lines, on_url)| async move {
            loop {
                if let Some(line) = lines.lines.pop_front() {
                    if let Some(line) = handle_stdout_line(on_url.as_ref(), line).await? {
                        return Ok(Some((line, (stdout, lines, on_url))));
                    }
                } else if lines.ended {
                    return Ok(None);
                } else if let Some(chunk) = stdout.next().await {
                    lines.push(&chunk?)?;
                } else {
                    lines.end();
                }
            }
        })
        .boxed()
    }
}

/// `makeAntigravityStderrHandler`: finds the sign-in links in the agent's stderr.
pub struct AntigravityStderrHandler {
    on_authorization_url: Option<OnAuthorizationUrlFn>,
    pending: String,
}

pub fn make_antigravity_stderr_handler(
    on_authorization_url: Option<OnAuthorizationUrlFn>,
) -> AntigravityStderrHandler {
    AntigravityStderrHandler {
        on_authorization_url,
        pending: String::new(),
    }
}

impl AntigravityStderrHandler {
    pub async fn handle(&mut self, text: &str) -> Result<(), AcpErrorSurface> {
        let buffered = std::mem::take(&mut self.pending) + text;
        let (lines, pending) = buffered.rsplit_once('\n').unwrap_or(("", &buffered));
        if utf16_length(pending) <= MAX_BROWSER_HELPER_LINE_LENGTH {
            self.pending = pending.to_owned();
        }
        for line in lines.split('\n') {
            self.handle_line(line).await?;
        }
        Ok(())
    }

    async fn handle_line(&self, line: &str) -> Result<(), AcpErrorSurface> {
        let message = line.strip_suffix('\r').unwrap_or(line);
        if utf16_length(message) > MAX_BROWSER_HELPER_LINE_LENGTH {
            return Ok(());
        }
        let url = message
            .strip_prefix(ANTIGRAVITY_AUTH_STDOUT_PREFIX)
            .map(str::to_owned)
            .or_else(|| {
                let json = message.strip_prefix(ANTIGRAVITY_AUTH_BROWSER_MARKER)?;
                decode_browser_helper_url(json).ok()
            });
        let request = url
            .and_then(|url| read_authorization_url(&url, AntigravityAuthorizationKind::Loopback));
        match request {
            Some(request) => {
                forward_authorization_url(
                    self.on_authorization_url.as_ref(),
                    request.authorization_url,
                )
                .await
            }
            None => Ok(()),
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use futures::{FutureExt, TryStreamExt};
    use pretty_assertions::assert_eq;
    use serde_json::json;
    use tempfile::TempDir;

    use super::super::{AntigravityAuthMethod, is_antigravity_sign_in_required_error};
    use super::*;

    const AUTHORIZATION_URL: &str = concat!(
        "https://accounts.google.com/o/oauth2/v2/auth?response_type=code",
        "&client_id=test-client&redirect_uri=http%3A%2F%2F127.0.0.1%3A46353%2F",
        "&state=test-opaque-state&code_challenge=test-challenge&code_challenge_method=S256",
    );
    const HOST_WINDOWS: bool = cfg!(windows);

    fn auth_line() -> String {
        format!("{ANTIGRAVITY_AUTH_STDOUT_PREFIX}{AUTHORIZATION_URL}\n")
    }

    fn env(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect()
    }

    fn auth(
        auth_method: AntigravityAuthMethod,
        api_key: &str,
        gcp_project: &str,
        gcp_location: &str,
    ) -> AntigravityAuthConfig {
        AntigravityAuthConfig {
            auth_method,
            api_key: api_key.to_owned(),
            gcp_project: gcp_project.to_owned(),
            gcp_location: gcp_location.to_owned(),
        }
    }

    fn linux_profile() -> AntigravityProfile {
        let acp = "/t3/userdata/providers/antigravity/profile/antigravity-acp";
        AntigravityProfile {
            platform: "linux".to_owned(),
            gemini_home: "/t3/userdata/providers/antigravity/profile".to_owned(),
            acp_directory: acp.to_owned(),
            token_path: format!("{acp}/acp_token.json"),
            temp_directory: format!("{acp}/tmp"),
            browser_command: "managed-browser-helper".to_owned(),
            ca_bundle_path: None,
        }
    }

    fn spawn_input<'a>(
        profile: &'a AntigravityProfile,
        base_env: &'a HashMap<String, String>,
    ) -> AntigravityAcpSpawnOptions<'a> {
        AntigravityAcpSpawnOptions {
            executable_path: "/usr/bin/agy",
            profile,
            cwd: "/project",
            base_env: Some(base_env),
            auth: None,
            runtime_temp_directory: None,
        }
    }

    #[test]
    fn runs_agy_acp_with_an_isolated_profile() {
        let base_env = env(&[
            ("HOME", "/home/developer"),
            ("PATH", "/usr/bin"),
            ("GEMINI_API_KEY", "do-not-use-api-billing"),
            ("google_api_key", "case-insensitive-api-key"),
            ("GOOGLE_CLOUD_PROJECT", "do-not-use-project"),
            ("GOOGLE_CLOUD_LOCATION", "do-not-use-location"),
            ("GOOGLE_APPLICATION_CREDENTIALS", "/credentials.json"),
            ("GOOGLE_CLOUD_QUOTA_PROJECT", "do-not-use-quota-project"),
            ("GOOGLE_GENAI_USE_VERTEXAI", "true"),
            ("AGY_ACP_CCPA_PROJECT", "do-not-use-consumer-project"),
            ("AGY_ACP_ENABLE_OAUTH", "1"),
            ("GEMINI_HOME", "/shared-gemini-home"),
            ("gemini_home", "/alias-shared-home"),
            ("AGY_ACP_FORCE_FILE_STORAGE", "0"),
            ("agy_cli_disable_auto_update", "0"),
            ("BROWSER", "open-real-browser"),
            ("browser", "another-real-browser"),
            ("PYTHONUNBUFFERED", "0"),
            ("ELECTRON_RUN_AS_NODE", "0"),
            (
                "CHROME_CRASHPAD_PIPE_NAME",
                r"\\.\pipe\crashpad_50144_ZUJNJELFHHXPBIRT",
            ),
            (
                "chrome_crashpad_pipe_name",
                r"\\.\pipe\crashpad_stale_alias",
            ),
            ("CUSTOM_SETTING", "keep-this"),
        ]);
        let profile = linux_profile();
        let spawn = build_antigravity_acp_spawn_input(&spawn_input(&profile, &base_env));
        assert_eq!(
            spawn,
            AcpSpawnInput {
                command: "/usr/bin/agy".to_owned(),
                args: [
                    "acp",
                    "--disable-telemetry",
                    "--gemini-dir",
                    &profile.gemini_home,
                    "--app-data-dir",
                    "antigravity-acp",
                ]
                .map(str::to_owned)
                .to_vec(),
                cwd: "/project".to_owned(),
                extend_env: false,
                env: env(&[
                    ("HOME", "/home/developer"),
                    ("PATH", "/usr/bin"),
                    ("CUSTOM_SETTING", "keep-this"),
                    ("SSH_CONNECTION", "127.0.0.1 0 127.0.0.1 0"),
                    ("GEMINI_HOME", &profile.gemini_home),
                    ("AGY_ACP_FORCE_FILE_STORAGE", "1"),
                    ("AGY_CLI_DISABLE_AUTO_UPDATE", "1"),
                    ("BROWSER", &profile.browser_command),
                    ("PYTHONUNBUFFERED", "1"),
                    ("ELECTRON_RUN_AS_NODE", "1"),
                    ("TMPDIR", &profile.temp_directory),
                ]),
            }
        );
    }

    #[test]
    fn passes_only_the_configured_methods_credential() {
        let base_env = env(&[("PATH", "/usr/bin"), ("GOOGLE_API_KEY", "ambient-key")]);
        let profile = linux_profile();
        let spawn_for = |auth: AntigravityAuthConfig| {
            build_antigravity_acp_spawn_input(&AntigravityAcpSpawnOptions {
                auth: Some(&auth),
                ..spawn_input(&profile, &base_env)
            })
            .env
        };
        let gemini_key = spawn_for(auth(
            AntigravityAuthMethod::GeminiApiKey,
            "gemini-secret",
            "proj",
            "us-central1",
        ));
        assert_eq!(gemini_key["GEMINI_API_KEY"], "gemini-secret");
        assert!(!gemini_key.contains_key("GOOGLE_API_KEY"));
        assert!(!gemini_key.contains_key("GOOGLE_CLOUD_PROJECT"));

        let vertex_key = spawn_for(auth(
            AntigravityAuthMethod::AgentPlatform,
            "vertex-secret",
            "",
            "",
        ));
        assert_eq!(vertex_key["GOOGLE_API_KEY"], "vertex-secret");
        assert!(!vertex_key.contains_key("GEMINI_API_KEY"));

        let business = spawn_for(auth(
            AntigravityAuthMethod::OauthBusiness,
            "ignored",
            "proj",
            "us-central1",
        ));
        assert!(!business.contains_key("GEMINI_API_KEY"));
        assert!(!business.contains_key("GOOGLE_API_KEY"));

        // Only the Google account method has the `--login` sign-in that works without the keyring.
        for env in [gemini_key, vertex_key, business] {
            assert!(!env.contains_key("SSH_CONNECTION"));
        }
        let personal = spawn_for(ANTIGRAVITY_PERSONAL_AUTH);
        assert_eq!(personal["SSH_CONNECTION"], "127.0.0.1 0 127.0.0.1 0");
    }

    #[test]
    fn isolates_temp_and_tmp_to_the_profile_directory_on_windows() {
        let temp = r"C:\state\providers\antigravity\profile\antigravity-acp\tmp";
        let profile = AntigravityProfile {
            platform: "win32".to_owned(),
            temp_directory: temp.to_owned(),
            ..linux_profile()
        };
        let base_env = env(&[
            ("PATH", r"C:\Windows\system32"),
            ("TEMP", r"C:\Users\user\AppData\Local\Temp"),
        ]);
        let shared = build_antigravity_acp_spawn_input(&spawn_input(&profile, &base_env)).env;
        assert_eq!((&*shared["TEMP"], &*shared["TMP"]), (temp, temp));
        let run = format!(r"{temp}\run-1");
        let per_run = build_antigravity_acp_spawn_input(&AntigravityAcpSpawnOptions {
            runtime_temp_directory: Some(&run),
            ..spawn_input(&profile, &base_env)
        })
        .env;
        assert_eq!((&per_run["TEMP"], &per_run["TMP"]), (&run, &run));
    }

    #[test]
    fn rejects_other_origins_ambiguous_state_and_non_loopback_redirects() {
        let kind = AntigravityAuthorizationKind::Loopback;
        assert!(parse_antigravity_authorization_url(AUTHORIZATION_URL, kind).is_ok());
        let replace = |from: &str, to: &str| AUTHORIZATION_URL.replacen(from, to, 1);
        for invalid in [
            replace("https:", "http:"),
            replace("accounts.google.com", "accounts.google.com.example.invalid"),
            replace("accounts.google.com", "secret@accounts.google.com"),
            replace("/o/oauth2/v2/auth", "/another-path"),
            format!("{AUTHORIZATION_URL}#secret-fragment"),
            format!("{AUTHORIZATION_URL}&state=another-state"),
            replace("test-opaque-state", ""),
            replace("test-opaque-state", "opaque%0astate"),
            replace("127.0.0.1", "localhost"),
            replace("127.0.0.1", "169.254.169.254"),
            replace("46353", "80"),
            replace("46353", "70000"),
            replace("46353%2F", "46353%2Fother"),
            replace("response_type=code", "response_type=token"),
            "not a URL containing secret-code".to_owned(),
        ] {
            let error = parse_antigravity_authorization_url(&invalid, kind).unwrap_err();
            // The fixed text retains nothing of the URL.
            assert_eq!(
                error,
                auth_support_error("Antigravity returned an invalid Google sign-in URL."),
                "{invalid}"
            );
        }
    }

    #[test]
    fn accepts_the_agy_clis_link_and_only_a_code_or_page_url_for_that_sign_in() {
        let login_url = "https://accounts.google.com/o/oauth2/auth?access_type=offline&code_challenge_method=S256&redirect_uri=https%3A%2F%2Fantigravity.google%2Foauth-callback&response_type=code&state=login-state";
        let code = AntigravityAuthorizationKind::Code;
        let pending = parse_antigravity_authorization_url(login_url, code).unwrap();
        assert_eq!(
            pending.redirect_uri,
            "https://antigravity.google/oauth-callback"
        );
        for other in [
            login_url.replace("antigravity.google", "antigravity.google.example.invalid"),
            login_url.replace("/o/oauth2/auth", "/o/oauth2/v2/auth"),
        ] {
            assert!(parse_antigravity_authorization_url(&other, code).is_err());
        }
        assert!(parse_antigravity_authorization_url(login_url, Default::default()).is_err());

        let page = "https://antigravity.google/oauth-callback?state=login-state&code=4%2F0Ab-c";
        let respond = |response: &str| antigravity_login_response(&pending, response);
        assert_eq!(
            respond(" 4/0Ab-code_1.x~ ").as_deref(),
            Some("4/0Ab-code_1.x~")
        );
        assert_eq!(respond(page).as_deref(), Some(page));
        for invalid in [
            String::new(),
            "4/0Ab code".to_owned(),
            "4/0Ab\nsecond line".to_owned(),
            page.replace("login-state", "other-state"),
            page.replace("antigravity.google", "evil.example"),
            page.replace("&code=4%2F0Ab-c", ""),
            format!("{page}&code=again"),
        ] {
            assert_eq!(respond(&invalid), None, "{invalid}");
        }
    }

    type Urls = Arc<Mutex<Vec<String>>>;

    fn recorder() -> (Option<OnAuthorizationUrlFn>, Urls) {
        let urls = Urls::default();
        let recorded = Arc::clone(&urls);
        let on_url: OnAuthorizationUrlFn = Arc::new(move |url| {
            recorded.lock().unwrap().push(url);
            async { Ok(()) }.boxed()
        });
        (Some(on_url), urls)
    }

    async fn transform(
        on_url: Option<OnAuthorizationUrlFn>,
        chunks: Vec<Vec<u8>>,
    ) -> Result<String, AcpErrorSurface> {
        let stdout = futures::stream::iter(chunks.into_iter().map(Ok));
        let lines: Vec<Vec<u8>> = make_antigravity_stdout_transform(on_url)(stdout)
            .try_collect()
            .await?;
        Ok(String::from_utf8(lines.concat()).unwrap())
    }

    #[tokio::test]
    async fn handles_fragmented_login_lines_between_json_messages() {
        let before = "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\r\n";
        let after = "{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"text\":\"café\"}}\n";
        let (prefix_start, prefix_end) = ANTIGRAVITY_AUTH_STDOUT_PREFIX.split_at(7);
        let (url_start, url_end) = AUTHORIZATION_URL.split_at(40);
        let chunks = [
            format!("{before}{prefix_start}"),
            prefix_end.to_owned(),
            url_start.to_owned(),
            format!("{url_end}\r"),
            format!("\n{after}"),
        ]
        .map(String::into_bytes)
        .to_vec();
        let (on_url, urls) = recorder();
        assert_eq!(
            transform(on_url, chunks).await,
            Ok(format!("{before}{after}"))
        );
        assert_eq!(*urls.lock().unwrap(), [AUTHORIZATION_URL]);
    }

    #[tokio::test]
    async fn ends_normal_work_with_a_safe_sign_in_error() {
        let error = transform(None, vec![auth_line().into_bytes()])
            .await
            .unwrap_err();
        assert!(is_antigravity_sign_in_required_error(&error));
        assert!(!format!("{error:?}").contains("test-opaque-state"));
    }

    #[tokio::test]
    async fn preserves_typed_errors_from_the_flow_owner() {
        let failure = acp_error(auth_support_error("This sign-in flow has expired."));
        let returned = failure.clone();
        let on_url: OnAuthorizationUrlFn = Arc::new(move |_| {
            let failure = returned.clone();
            async move { Err(failure) }.boxed()
        });
        assert_eq!(
            transform(Some(on_url), vec![auth_line().into_bytes()]).await,
            Err(failure)
        );
    }

    #[tokio::test]
    async fn does_not_suppress_malformed_protocol_data_or_similar_login_messages() {
        for line in [
            "this is not JSON\n".to_owned(),
            format!(
                "{}{AUTHORIZATION_URL}\n",
                ANTIGRAVITY_AUTH_STDOUT_PREFIX.to_lowercase()
            ),
            format!(" {}", auth_line()),
        ] {
            let output = transform(None, vec![line.clone().into_bytes()]).await;
            assert_eq!(output, Ok(line.clone()));
            assert!(serde_json::from_str::<Value>(&line).is_err());
        }
    }

    #[tokio::test]
    async fn bounds_unfinished_protocol_lines() {
        let chunks = vec![vec![0; 16 * 1024 * 1024], b"x".to_vec()];
        assert_eq!(
            transform(None, chunks).await,
            Err(acp_error(auth_support_error(
                "Antigravity sent a protocol line that is too large."
            )))
        );
    }

    async fn stderr_urls(parts: &[&str]) -> Vec<String> {
        let (on_url, urls) = recorder();
        let mut handler = make_antigravity_stderr_handler(on_url);
        for part in parts {
            handler.handle(part).await.unwrap();
        }
        drop(handler);
        Arc::into_inner(urls).unwrap().into_inner().unwrap()
    }

    fn marker_line(url: &str) -> String {
        format!("{ANTIGRAVITY_AUTH_BROWSER_MARKER}{}\n", json!(url))
    }

    #[tokio::test]
    async fn forwards_fragmented_native_sign_in_urls() {
        let line = format!("{ANTIGRAVITY_AUTH_STDOUT_PREFIX}{AUTHORIZATION_URL}\r\n");
        let urls = stderr_urls(&[
            &format!("native log\n{}", &line[..40]),
            &line[40..90],
            &format!("{}another native log\n", &line[90..]),
        ])
        .await;
        assert_eq!(urls, [AUTHORIZATION_URL]);
    }

    #[tokio::test]
    async fn rejects_interactive_sign_in_during_normal_work() {
        let error = make_antigravity_stderr_handler(None)
            .handle(&auth_line())
            .await
            .unwrap_err();
        assert!(is_antigravity_sign_in_required_error(&error));
    }

    #[tokio::test]
    async fn forwards_an_accepted_browser_helper_url_larger_than_8_kib() {
        let long = format!("{AUTHORIZATION_URL}&scope={}", "a".repeat(9_000));
        assert_eq!(stderr_urls(&[&marker_line(&long)]).await, [long]);
    }

    #[tokio::test]
    async fn forwards_a_fragmented_browser_helper_url_without_exposing_other_stderr() {
        let line = marker_line(AUTHORIZATION_URL);
        let urls = stderr_urls(&[
            &format!("native log\n{}", &line[..12]),
            &line[12..70],
            &format!("{}another native log\n", &line[70..]),
        ])
        .await;
        assert_eq!(urls, [AUTHORIZATION_URL]);
    }

    #[tokio::test]
    async fn ignores_malformed_and_similar_browser_helper_messages() {
        let urls = stderr_urls(&[
            &format!(" {}", marker_line(AUTHORIZATION_URL)),
            &format!("{ANTIGRAVITY_AUTH_BROWSER_MARKER}{AUTHORIZATION_URL}\n"),
            &marker_line("https://example.com"),
            &format!("{ANTIGRAVITY_AUTH_STDOUT_PREFIX}https://example.com\n"),
            &format!(" {}", auth_line()),
        ])
        .await;
        assert_eq!(urls, Vec::<String>::new());
    }

    fn passing_preflight() -> BrowserPreflightResult {
        BrowserPreflightResult {
            stderr: CollectedText {
                bytes: marker_line(BROWSER_PREFLIGHT_URL).into_bytes(),
                truncated: false,
            },
            ..BrowserPreflightResult::default()
        }
    }

    /// Services whose browser helper answers as the real one does, counting its runs.
    fn services(bundles: &[&str]) -> (AntigravityProfileServices, Arc<AtomicUsize>) {
        let runs = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&runs);
        let bundles: Vec<String> = bundles.iter().map(|path| (*path).to_owned()).collect();
        let services = AntigravityProfileServices {
            host: HostProcess {
                executable_path: "/fake/node".to_owned(),
                is_executable: false,
                arguments: Vec::new(),
                platform: host_process::platform().to_owned(),
                environment: HashMap::new(),
            },
            home_directory: "/no-such-home".to_owned(),
            exists: Arc::new(move |path| bundles.iter().any(|bundle| bundle == path)),
            run_browser_preflight: Arc::new(move |_| {
                counted.fetch_add(1, Ordering::SeqCst);
                async { Ok(passing_preflight()) }.boxed()
            }),
            sleep: Arc::new(|duration| Box::pin(tokio::time::sleep(duration))),
        };
        (services, runs)
    }

    struct Fixture {
        directory: TempDir,
    }

    impl Fixture {
        fn new() -> Self {
            Self {
                directory: tempfile::tempdir().unwrap(),
            }
        }

        fn path(&self, segments: &[&str]) -> String {
            join(&self.directory.path().to_string_lossy(), segments)
        }

        fn write(&self, segments: &[&str], content: &str) {
            let path = self.path(segments);
            std::fs::create_dir_all(dirname(&path)).unwrap();
            std::fs::write(path, content).unwrap();
        }

        fn read(&self, segments: &[&str]) -> Option<String> {
            read_optional(&self.path(segments))
        }

        fn input(&self) -> PrepareAntigravityProfileInput {
            PrepareAntigravityProfileInput {
                profile_directory: self.path(&["profile"]),
                user_home: Some(self.path(&["home"])),
                ..PrepareAntigravityProfileInput::default()
            }
        }

        async fn prepare(&self) -> AntigravityProfile {
            prepare_antigravity_profile(self.input(), &services(&[]).0)
                .await
                .unwrap()
        }
    }

    async fn prepare_spawn(bundles: &[&str], pairs: &[(&str, &str)]) -> HashMap<String, String> {
        let fixture = Fixture::new();
        let base_env = env(pairs);
        let input = PrepareAntigravityProfileInput {
            platform: Some("linux".to_owned()),
            base_env: Some(base_env.clone()),
            ..fixture.input()
        };
        let profile = prepare_antigravity_profile(input, &services(bundles).0)
            .await
            .unwrap();
        build_antigravity_acp_spawn_input(&spawn_input(&profile, &base_env)).env
    }

    #[tokio::test]
    async fn launches_linux_agents_with_the_first_available_ca_bundle() {
        let system = ["/etc/pki/tls/certs/ca-bundle.crt", "/etc/ssl/cert.pem"];
        let nix = "/nix/store/nss-cacert/etc/ssl/certs/ca-bundle.crt";
        let nix_env = [("NIX_SSL_CERT_FILE", nix)];
        let relative = "certs/local.pem";
        for (bundles, pairs, expected) in [
            (system.to_vec(), vec![], Some(system[0])),
            (vec![nix, system[0], system[1]], nix_env.to_vec(), Some(nix)),
            (system.to_vec(), nix_env.to_vec(), Some(system[0])),
            (
                vec![relative, system[0], system[1]],
                vec![("NIX_SSL_CERT_FILE", relative)],
                Some(system[0]),
            ),
            (vec![], vec![], None),
        ] {
            let env = prepare_spawn(&bundles, &pairs).await;
            assert_eq!(env.get("SSL_CERT_FILE").map(String::as_str), expected);
        }
    }

    #[tokio::test]
    async fn preserves_explicit_certificate_files_and_directories_in_linux_launches() {
        let bundles = ["/etc/ssl/certs/ca-certificates.crt"];
        let file = prepare_spawn(&bundles, &[("SSL_CERT_FILE", "/custom/ca.pem")]).await;
        assert_eq!(file["SSL_CERT_FILE"], "/custom/ca.pem");
        let directory = prepare_spawn(&bundles, &[("SSL_CERT_DIR", "/custom/certs")]).await;
        assert_eq!(directory["SSL_CERT_DIR"], "/custom/certs");
        assert!(!directory.contains_key("SSL_CERT_FILE"));
    }

    fn packaged_services() -> AntigravityProfileServices {
        let (mut services, _) = services(&[]);
        services.host.is_executable = true;
        services.host.executable_path = "/packaged/t3".to_owned();
        services
    }

    #[tokio::test]
    async fn stands_in_for_the_browser_itself_without_any_node() {
        let fixture = Fixture::new();
        let commands = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&commands);
        let mut services = packaged_services();
        services.run_browser_preflight = Arc::new(move |command| {
            seen.lock().unwrap().push(command);
            async { Ok(passing_preflight()) }.boxed()
        });
        let input = PrepareAntigravityProfileInput {
            base_env: Some(env(&[("PATH", "")])),
            ..fixture.input()
        };
        let profile = prepare_antigravity_profile(input, &services).await.unwrap();
        assert_eq!(
            profile.browser_command,
            "'/packaged/t3' '__antigravity-browser' '%s'"
        );
        let commands = commands.lock().unwrap();
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].command, "/packaged/t3");
        assert_eq!(
            commands[0].args,
            ["__antigravity-browser", BROWSER_PREFLIGHT_URL]
        );
    }

    #[tokio::test]
    async fn preflights_the_no_browser_helper_and_creates_private_directories_only() {
        let fixture = Fixture::new();
        let commands = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&commands);
        let (mut services, _) = services(&[]);
        services.run_browser_preflight = Arc::new(move |command| {
            seen.lock().unwrap().push(command);
            async { Ok(passing_preflight()) }.boxed()
        });
        let profile = prepare_antigravity_profile(fixture.input(), &services)
            .await
            .unwrap();
        assert_eq!(profile.gemini_home, fixture.path(&["profile"]));
        assert!(Path::new(&profile.acp_directory).exists());
        assert!(!Path::new(&profile.token_path).exists());
        #[cfg(unix)]
        for directory in [&profile.gemini_home, &profile.acp_directory] {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(directory).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
        {
            let commands = commands.lock().unwrap();
            assert_eq!(commands.len(), 1);
            assert_eq!(commands[0].command, "/fake/node");
            assert_eq!(
                commands[0].args,
                ["__antigravity-browser", BROWSER_PREFLIGHT_URL]
            );
            assert_eq!(commands[0].env["BROWSER"], profile.browser_command);
        }

        std::fs::write(&profile.token_path, "synthetic-token-fixture").unwrap();
        fixture.prepare().await;
        assert_eq!(
            read_optional(&profile.token_path).as_deref(),
            Some("synthetic-token-fixture")
        );
    }

    #[tokio::test]
    async fn rejects_a_helper_that_answers_anything_else() {
        let failed = |change: fn(&mut BrowserPreflightResult)| {
            let mut result = passing_preflight();
            change(&mut result);
            result
        };
        for result in [
            failed(|result| result.exit_code = 1),
            failed(|result| result.stdout.bytes.push(b'x')),
            failed(|result| result.stderr.truncated = true),
            failed(|result| result.stderr.bytes.push(b'x')),
        ] {
            let fixture = Fixture::new();
            let (mut services, _) = services(&[]);
            services.run_browser_preflight = Arc::new(move |_| {
                let result = result.clone();
                async move { Ok(result) }.boxed()
            });
            let error = prepare_antigravity_profile(fixture.input(), &services)
                .await
                .unwrap_err();
            assert_eq!(
                error.detail,
                "Antigravity browser suppression could not be verified."
            );
            assert!(!Path::new(&fixture.path(&["profile"])).exists());
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn links_only_the_users_existing_global_skill_directories() {
        let fixture = Fixture::new();
        let config_skills = fixture.path(&["home", ".gemini", "config", "skills"]);
        let cli_skills = fixture.path(&["home", ".gemini", "antigravity-cli", "skills"]);
        let config_link = fixture.path(&["profile", "config", "skills"]);
        let cli_link = fixture.path(&["profile", "antigravity-cli", "skills"]);
        let link_of = |link: &str| {
            std::fs::read_link(link)
                .ok()
                .map(|target| target.to_string_lossy().into_owned())
        };
        std::fs::create_dir_all(join(&config_skills, &["review"])).unwrap();

        fixture.prepare().await;
        assert_eq!(link_of(&config_link).as_ref(), Some(&config_skills));
        assert_eq!(link_of(&cli_link), None);
        assert!(Path::new(&join(&config_link, &["review"])).exists());
        assert_eq!(
            fixture.read(&["profile", "config", "mcp_config.json"]),
            None
        );

        // The harness leaves an empty folder where the link was skipped.
        std::fs::create_dir_all(&cli_link).unwrap();
        fixture.prepare().await;
        assert!(std::fs::symlink_metadata(&cli_link).unwrap().is_dir());

        std::fs::create_dir_all(&cli_skills).unwrap();
        std::fs::remove_file(&config_link).unwrap();
        std::fs::create_dir_all(join(&config_link, &["own-skill"])).unwrap();
        fixture.prepare().await;
        assert_eq!(link_of(&cli_link).as_ref(), Some(&cli_skills));
        assert!(Path::new(&join(&config_link, &["own-skill"])).exists());
        assert!(std::fs::symlink_metadata(&config_link).unwrap().is_dir());

        std::fs::remove_file(&cli_link).unwrap();
        std::os::unix::fs::symlink(fixture.path(&["elsewhere"]), &cli_link).unwrap();
        fixture.prepare().await;
        assert_eq!(link_of(&cli_link).as_ref(), Some(&cli_skills));

        std::fs::remove_dir_all(&cli_skills).unwrap();
        fixture.prepare().await;
        assert_eq!(link_of(&cli_link), None);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn links_the_users_global_rule_files_and_never_replaces_the_profiles_own() {
        let fixture = Fixture::new();
        fixture.write(&["home", ".gemini", "AGENTS.md"], "global agents rule");
        fixture.write(&["home", ".gemini", "GEMINI.md"], "global gemini rule");
        fixture.write(&["home", ".gemini", "config", "AGENTS.md"], "config agents");
        fixture.write(&["home", ".gemini", "config", "GEMINI.md"], "config gemini");
        fixture.write(
            &["home", ".gemini", "config", "rules", "custom.md"],
            "global custom rule",
        );
        fixture.write(
            &["home", ".gemini", "config", "mcp_config.json"],
            r#"{"mcpServers":{}}"#,
        );
        fixture.write(
            &["home", ".gemini", "config", "skills.json"],
            r#"{"entries":[{"path":"/tmp/shared-skills"}]}"#,
        );
        fixture.prepare().await;
        for segments in ANTIGRAVITY_USER_CONFIG_FILES {
            assert_eq!(
                std::fs::read_link(join(&fixture.path(&["profile"]), segments)).unwrap(),
                PathBuf::from(join(&fixture.path(&["home", ".gemini"]), segments))
            );
        }
        assert_eq!(
            std::fs::read_link(fixture.path(&["profile", "config", "rules"])).unwrap(),
            PathBuf::from(fixture.path(&["home", ".gemini", "config", "rules"]))
        );

        for segments in [
            &["home", ".gemini", "AGENTS.md"][..],
            &["home", ".gemini", "config", "skills.json"],
            &["profile", "GEMINI.md"],
        ] {
            std::fs::remove_file(fixture.path(segments)).unwrap();
        }
        std::fs::remove_dir_all(fixture.path(&["home", ".gemini", "config", "rules"])).unwrap();
        fixture.write(&["profile", "GEMINI.md"], "profile's own rule");
        fixture.prepare().await;
        for segments in [
            &["profile", "AGENTS.md"][..],
            &["profile", "config", "skills.json"],
            &["profile", "config", "rules"],
        ] {
            assert!(std::fs::symlink_metadata(fixture.path(segments)).is_err());
        }
        assert_eq!(
            fixture.read(&["profile", "GEMINI.md"]).as_deref(),
            Some("profile's own rule")
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn links_the_users_mcp_config_over_the_cli_placeholder_only() {
        let fixture = Fixture::new();
        let user_mcp = fixture.path(&["home", ".gemini", "config", "mcp_config.json"]);
        let profile_mcp = fixture.path(&["profile", "config", "mcp_config.json"]);
        fixture.write(
            &["home", ".gemini", "config", "mcp_config.json"],
            r#"{"mcpServers":{"hub":{"serverUrl":"x"}}}"#,
        );
        fixture.write(&["profile", "config", "mcp_config.json"], "");

        fixture.prepare().await;
        assert_eq!(
            std::fs::read_link(&profile_mcp).unwrap(),
            PathBuf::from(&user_mcp)
        );

        std::fs::remove_file(&profile_mcp).unwrap();
        fixture.write(
            &["profile", "config", "mcp_config.json"],
            r#"{"mcpServers":{"own":{"command":"x"}}}"#,
        );
        fixture.prepare().await;
        assert_eq!(
            fixture
                .read(&["profile", "config", "mcp_config.json"])
                .as_deref(),
            Some(r#"{"mcpServers":{"own":{"command":"x"}}}"#)
        );
    }

    #[tokio::test]
    async fn copies_the_users_mcp_config_on_windows_and_keeps_the_session_entry_isolated() {
        let fixture = Fixture::new();
        let prepare = async || {
            let input = PrepareAntigravityProfileInput {
                platform: Some("win32".to_owned()),
                ..fixture.input()
            };
            prepare_antigravity_profile(input, &services(&[]).0)
                .await
                .unwrap();
        };
        let user_mcp = ["home", ".gemini", "config", "mcp_config.json"];
        let profile_mcp = ["profile", "config", "mcp_config.json"];
        let user_text = r#"{"mcpServers":{"hub":{"serverUrl":"x"}}}"#;
        let session_text = r#"{"mcpServers":{"hub":{"serverUrl":"x"},"t3-code":{"command":"y"}}}"#;
        fixture.write(&user_mcp, user_text);
        fixture.write(&profile_mcp, "");

        prepare().await;
        assert_eq!(fixture.read(&profile_mcp).as_deref(), Some(user_text));

        fixture.write(&profile_mcp, session_text);
        prepare().await;
        assert_eq!(fixture.read(&profile_mcp).as_deref(), Some(session_text));
        assert_eq!(fixture.read(&user_mcp).as_deref(), Some(user_text));
    }

    #[tokio::test]
    async fn copies_the_users_global_rule_files_on_windows_and_keeps_the_profiles_own() {
        let fixture = Fixture::new();
        let prepare = async || {
            let input = PrepareAntigravityProfileInput {
                platform: Some("win32".to_owned()),
                ..fixture.input()
            };
            prepare_antigravity_profile(input, &services(&[]).0)
                .await
                .unwrap();
            [
                &["profile", "AGENTS.md"][..],
                &["profile", "GEMINI.md"],
                &["profile", "config", "skills.json"],
            ]
            .map(|segments| fixture.read(segments))
        };
        let some = |text: &str| Some(text.to_owned());
        let user_gemini = ["home", ".gemini", "GEMINI.md"];
        let user_skills = ["home", ".gemini", "config", "skills.json"];
        fixture.write(&["home", ".gemini", "AGENTS.md"], "global agents rule");
        fixture.write(&user_gemini, "global gemini rule");
        fixture.write(&user_skills, r#"{"entries":[]}"#);
        assert_eq!(
            prepare().await,
            [
                some("global agents rule"),
                some("global gemini rule"),
                some(r#"{"entries":[]}"#),
            ]
        );

        fixture.write(&["home", ".gemini", "AGENTS.md"], "edited agents rule");
        std::fs::remove_file(fixture.path(&user_gemini)).unwrap();
        fixture.write(&user_skills, r#"{"entries":[{"path":"/skills"}]}"#);
        assert_eq!(
            prepare().await,
            [
                some("edited agents rule"),
                None,
                some(r#"{"entries":[{"path":"/skills"}]}"#),
            ]
        );

        fixture.write(&["profile", "GEMINI.md"], "profile's own rule");
        fixture.write(&user_gemini, "global gemini rule");
        std::fs::remove_file(fixture.path(&user_skills)).unwrap();
        assert_eq!(
            prepare().await,
            [some("edited agents rule"), some("profile's own rule"), None]
        );
    }

    #[tokio::test]
    async fn rewrites_the_gcp_block_on_every_launch_and_never_stores_the_api_key() {
        let fixture = Fixture::new();
        let settings = ["profile", "antigravity-acp", "settings.json"];
        let input = PrepareAntigravityProfileInput {
            auth: Some(auth(
                AntigravityAuthMethod::AgentPlatform,
                "vertex-secret",
                "proj",
                "us-central1",
            )),
            ..fixture.input()
        };
        prepare_antigravity_profile(input, &services(&[]).0)
            .await
            .unwrap();
        let first = fixture.read(&settings).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&first).unwrap(),
            json!({
                "auth": { "type": "agent-platform" },
                "gcp": { "project": "proj", "location": "us-central1" },
            })
        );
        assert!(!first.contains("vertex-secret"));

        fixture.prepare().await;
        let second = fixture.read(&settings).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&second).unwrap(),
            json!({ "auth": { "type": "oauth-personal" } })
        );
    }

    /// A clock that moves only when the test says so.
    #[derive(Clone)]
    struct TestClock(Arc<tokio::sync::watch::Sender<Duration>>);

    impl TestClock {
        fn new() -> Self {
            Self(Arc::new(tokio::sync::watch::channel(Duration::ZERO).0))
        }

        fn sleep(&self, duration: Duration) -> futures::future::BoxFuture<'static, ()> {
            let mut now = self.0.subscribe();
            let deadline = *now.borrow() + duration;
            async move {
                let _ = now.wait_for(|now| *now >= deadline).await;
            }
            .boxed()
        }

        async fn advance(&self, seconds: u64) {
            self.0
                .send_modify(|now| *now += Duration::from_secs(seconds));
            // Lets whatever the new time woke run.
            for _ in 0..8 {
                tokio::task::yield_now().await;
            }
        }
    }

    /// `services` on `clock`, with a helper that reports its start and exits after `exit_delay`
    /// seconds, or never.
    fn helper_on(
        clock: &TestClock,
        exit_delay: Option<u64>,
    ) -> (
        AntigravityProfileServices,
        tokio::sync::mpsc::UnboundedReceiver<()>,
    ) {
        let (started, starts) = tokio::sync::mpsc::unbounded_channel();
        let (mut services, _) = services(&[]);
        let helper_clock = clock.clone();
        services.run_browser_preflight = Arc::new(move |_| {
            let started = started.clone();
            let exit = exit_delay.map(|delay| helper_clock.sleep(Duration::from_secs(delay)));
            async move {
                let _ = started.send(());
                match exit {
                    Some(exit) => exit.await,
                    None => std::future::pending().await,
                }
                Ok(passing_preflight())
            }
            .boxed()
        });
        let timeout_clock = clock.clone();
        services.sleep = Arc::new(move |duration| timeout_clock.sleep(duration));
        (services, starts)
    }

    fn prepare_in_background(
        input: PrepareAntigravityProfileInput,
        services: AntigravityProfileServices,
    ) -> tokio::task::JoinHandle<Result<AntigravityProfile, AuthSupportTransportError>> {
        tokio::spawn(async move { prepare_antigravity_profile(input, &services).await })
    }

    #[tokio::test]
    async fn allows_a_browser_preflight_that_takes_longer_than_five_seconds() {
        let fixture = Fixture::new();
        let clock = TestClock::new();
        let (slow, mut starts) = helper_on(&clock, Some(20));
        let preparing = prepare_in_background(fixture.input(), slow);
        starts.recv().await.unwrap();
        clock.advance(20).await;
        preparing.await.unwrap().unwrap();
        assert!(starts.try_recv().is_err());
    }

    #[tokio::test]
    async fn fails_a_hung_preflight_and_verifies_again_on_the_next_open() {
        let fixture = Fixture::new();
        let clock = TestClock::new();
        let (hung, mut starts) = helper_on(&clock, None);
        let preparing = prepare_in_background(fixture.input(), hung);
        starts.recv().await.unwrap();
        clock.advance(29).await;
        assert!(!preparing.is_finished());
        clock.advance(1).await;
        let error = preparing.await.unwrap().unwrap_err();
        assert_eq!(
            error.detail,
            "Antigravity browser suppression verification timed out."
        );
        let (recovered, runs) = services(&[]);
        prepare_antigravity_profile(fixture.input(), &recovered)
            .await
            .unwrap();
        assert_eq!(runs.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn rejects_python_browser_delimiter_collisions_before_starting_a_helper() {
        for (platform, runtime) in [
            ("linux", "/bad:path/node"),
            ("win32", "C:/bad;path/node.exe"),
        ] {
            let fixture = Fixture::new();
            let (services, runs) = services(&[]);
            let input = PrepareAntigravityProfileInput {
                platform: Some(platform.to_owned()),
                runtime_executable_path: Some(runtime.to_owned()),
                ..fixture.input()
            };
            let error = prepare_antigravity_profile(input, &services)
                .await
                .unwrap_err();
            assert_eq!(
                error.detail,
                "The T3 runtime path cannot be used to suppress Antigravity browser launches."
            );
            assert_eq!(runs.load(Ordering::SeqCst), 0);
            assert!(!Path::new(&fixture.path(&["profile"])).exists());
        }
    }
}

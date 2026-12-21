use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::Path;
use std::time::Duration;

use ortres_paths::normalize_posix_path;
use ortres_shared::agent_scope::RAISE_OOM_SCORE_LINE;
use uuid::Uuid;

use super::AcpProcessGroupTerminationError;

const ENOENT: i32 = 2;
const EBUSY: i32 = 16;
const ENOTEMPTY: i32 = 39;
const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;
const TERMINATION_ATTEMPTS: usize = 200;
const TERMINATION_POLL_INTERVAL: Duration = Duration::from_millis(10);

pub trait AcpLinuxCgroupLease: Send + Sync {
    fn contains(&self, pid: i64) -> bool;
    fn exists(&self) -> bool;
    fn path(&self) -> &str;
    fn relative_path(&self) -> &str;
    fn kill(&self) -> io::Result<()>;
    fn populated(&self) -> io::Result<bool>;
    fn remove(&self) -> io::Result<()>;
}

impl AcpLinuxCgroupLease for Box<dyn AcpLinuxCgroupLease> {
    fn contains(&self, pid: i64) -> bool {
        (**self).contains(pid)
    }

    fn exists(&self) -> bool {
        (**self).exists()
    }

    fn path(&self) -> &str {
        (**self).path()
    }

    fn relative_path(&self) -> &str {
        (**self).relative_path()
    }

    fn kill(&self) -> io::Result<()> {
        (**self).kill()
    }

    fn populated(&self) -> io::Result<bool> {
        (**self).populated()
    }

    fn remove(&self) -> io::Result<()> {
        (**self).remove()
    }
}

pub trait AcpLinuxCgroupController {
    fn create(&self) -> Option<Box<dyn AcpLinuxCgroupLease>>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cgroup2Mount {
    pub mount_point: String,
    pub root: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinuxCgroupWrappedCommand {
    pub command: String,
    pub args: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LinuxCgroupLease {
    path: String,
    relative_path: String,
}

impl AcpLinuxCgroupLease for LinuxCgroupLease {
    fn contains(&self, pid: i64) -> bool {
        let Ok(contents) = fs::read_to_string(format!("/proc/{pid}/cgroup")) else {
            return false;
        };
        parse_unified_cgroup_path(&contents).as_deref() == Some(self.relative_path.as_str())
    }

    fn exists(&self) -> bool {
        Path::new(&self.path).exists()
    }

    fn path(&self) -> &str {
        &self.path
    }

    fn relative_path(&self) -> &str {
        &self.relative_path
    }

    fn kill(&self) -> io::Result<()> {
        fs::write(node_join(&self.path, "cgroup.kill"), "1\n")
    }

    fn populated(&self) -> io::Result<bool> {
        let events_path = node_join(&self.path, "cgroup.events");
        let contents = fs::read_to_string(events_path)?;
        parse_cgroup_populated(&contents)
            .ok_or_else(|| io::Error::other("ACP cgroup.events has no populated state"))
    }

    fn remove(&self) -> io::Result<()> {
        remove_linux_cgroup_directories(Path::new(&self.path))
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct LinuxCgroupController;

impl LinuxCgroupController {
    pub fn create(&self) -> Option<Box<dyn AcpLinuxCgroupLease>> {
        create_linux_cgroup_lease()
    }
}

impl AcpLinuxCgroupController for LinuxCgroupController {
    fn create(&self) -> Option<Box<dyn AcpLinuxCgroupLease>> {
        create_linux_cgroup_lease()
    }
}

pub fn make_linux_cgroup_controller() -> LinuxCgroupController {
    LinuxCgroupController
}

pub fn decode_mount_info_path(value: &str) -> String {
    let characters: Vec<char> = value.chars().collect();
    let mut decoded = String::with_capacity(value.len());
    let mut index = 0;
    while index < characters.len() {
        if characters[index] == '\\'
            && index + 3 < characters.len()
            && characters[index + 1..=index + 3]
                .iter()
                .all(|character| matches!(character, '0'..='7'))
        {
            let octal: String = characters[index + 1..=index + 3].iter().collect();
            if let Ok(code) = u32::from_str_radix(&octal, 8)
                && let Some(character) = char::from_u32(code)
            {
                decoded.push(character);
                index += 4;
                continue;
            }
        }
        decoded.push(characters[index]);
        index += 1;
    }
    decoded
}

pub fn parse_unified_cgroup_path(contents: &str) -> Option<String> {
    let matches: Vec<&str> = contents
        .split(['\n', '\r', '\u{2028}', '\u{2029}'])
        .filter_map(|line| {
            line.strip_prefix("0::")
                .filter(|path| path.starts_with('/'))
        })
        .collect();
    (matches.len() == 1).then(|| matches[0].to_string())
}

pub fn is_safe_cgroup_path(value: &str) -> bool {
    value.starts_with('/') && !value.contains("(deleted)") && normalize_posix_path(value) == value
}

pub fn parse_cgroup2_mounts(contents: &str) -> Vec<Cgroup2Mount> {
    let mut mounts = Vec::new();
    for line in contents.split('\n') {
        let mut separators = line.split(" - ");
        let Some(mount) = separators.next() else {
            continue;
        };
        let Some(filesystem) = separators.next() else {
            continue;
        };
        if filesystem.split(' ').next() != Some("cgroup2") {
            continue;
        }
        let fields: Vec<&str> = mount.split(' ').collect();
        if fields.len() < 5 {
            continue;
        }
        mounts.push(Cgroup2Mount {
            mount_point: decode_mount_info_path(fields[4]),
            root: decode_mount_info_path(fields[3]),
        });
    }
    mounts
}

pub fn wrap_command_for_linux_cgroup(
    lease: &dyn AcpLinuxCgroupLease,
    command: &str,
    args: &[String],
) -> LinuxCgroupWrappedCommand {
    let script = [
        "lease_path=$1; expected=$2; shift 2",
        RAISE_OOM_SCORE_LINE,
        r#"printf "%s\n" "$$" > "$lease_path/cgroup.procs" || exit 125"#,
        "actual=",
        "while IFS= read -r line; do",
        r#"  case "$line" in 0::*) [ -z "$actual" ] || exit 126; actual=${line#0::};; esac"#,
        "done < /proc/self/cgroup || exit 125",
        r#"[ "$actual" = "$expected" ] || exit 126"#,
        "unset ELECTRON_RUN_AS_NODE T3_ACP_CGROUP_WRAPPER",
        "trap 'exit 125' 0",
        r#"[ -f "$1" ] && [ -x "$1" ] || { printf "%s: %s: not an executable file\n" "$0" "$1" >&2; exit 125; }"#,
        r#"exec "$@""#,
    ]
    .join("\n");
    let mut wrapped_args = vec![
        "-c".to_string(),
        script,
        "t3-acp-cgroup-wrapper".to_string(),
        lease.path().to_string(),
        lease.relative_path().to_string(),
        command.to_string(),
    ];
    wrapped_args.extend(args.iter().cloned());
    LinuxCgroupWrappedCommand {
        command: "/bin/sh".to_string(),
        args: wrapped_args,
    }
}

pub fn resolve_linux_cgroup_target_command(
    command: &str,
    cwd: &str,
    environment: &HashMap<String, String>,
) -> Option<String> {
    let path_environment = environment
        .get("PATH")
        .map(String::as_str)
        .unwrap_or("/usr/bin:/bin");
    let candidates: Vec<String> = if command.contains(host_path::sep()) {
        vec![host_path::resolve(cwd, command)]
    } else {
        path_environment
            .split(host_path::delimiter())
            .map(|entry| {
                let base = if entry.is_empty() {
                    cwd.to_string()
                } else if host_path::is_absolute(entry) {
                    entry.to_string()
                } else {
                    host_path::resolve(cwd, entry)
                };
                host_path::join(&base, command)
            })
            .collect()
    };
    for candidate in candidates {
        let Ok(metadata) = fs::metadata(&candidate) else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        if !is_executable(&metadata) {
            continue;
        }
        return Some(candidate);
    }
    None
}

pub type ProcessAlivePredicate<'a> = dyn Fn(i64) -> bool + 'a;
pub type ReadPopulatedFn<'a> = dyn Fn(&str) -> Option<bool> + 'a;
pub type RemovePathFn<'a> = dyn Fn(&str) + 'a;

#[derive(Default)]
pub struct SweepStaleLinuxCgroupSiblingsOptions<'a> {
    pub current_pid: Option<i64>,
    pub is_process_alive: Option<&'a ProcessAlivePredicate<'a>>,
    pub read_populated: Option<&'a ReadPopulatedFn<'a>>,
    pub remove: Option<&'a RemovePathFn<'a>>,
}

fn default_cgroup_owner_is_alive(pid: i64) -> bool {
    #[cfg(target_os = "linux")]
    {
        Path::new(&format!("/proc/{pid}")).exists()
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        true
    }
}

fn default_read_cgroup_populated(sibling_path: &str) -> Option<bool> {
    let contents = fs::read_to_string(node_join(sibling_path, "cgroup.events")).ok()?;
    parse_cgroup_populated(&contents)
}

fn default_remove_sibling(sibling_path: &str) {
    let _ = fs::remove_dir(sibling_path);
}

fn parse_cgroup_populated(contents: &str) -> Option<bool> {
    for line in contents.split('\n') {
        if line == "populated 0" {
            return Some(false);
        }
        if line == "populated 1" {
            return Some(true);
        }
    }
    None
}

fn stale_lease_owner_pid(name: &str) -> Option<i64> {
    let remainder = name.strip_prefix("t3-acp-")?;
    let (digits, _) = remainder.split_once('-')?;
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let parsed = digits.parse::<u64>().ok()?;
    if parsed > MAX_SAFE_INTEGER {
        return None;
    }
    Some(parsed as i64)
}

pub fn sweep_stale_linux_cgroup_siblings(
    parent_path: &str,
    options: SweepStaleLinuxCgroupSiblingsOptions<'_>,
) {
    let current_pid = options
        .current_pid
        .unwrap_or_else(|| i64::from(std::process::id()));
    let default_alive = default_cgroup_owner_is_alive;
    let is_process_alive = options
        .is_process_alive
        .unwrap_or(&default_alive as &ProcessAlivePredicate<'_>);
    let default_read = default_read_cgroup_populated;
    let read_populated = options
        .read_populated
        .unwrap_or(&default_read as &ReadPopulatedFn<'_>);
    let default_remove = default_remove_sibling;
    let remove = options
        .remove
        .unwrap_or(&default_remove as &RemovePathFn<'_>);
    let Ok(entries) = fs::read_dir(parent_path) else {
        return;
    };
    for entry in entries {
        let Ok(entry) = entry else {
            continue;
        };
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some(owner_pid) = stale_lease_owner_pid(name) else {
            continue;
        };
        if owner_pid <= 1 || owner_pid == current_pid {
            continue;
        }
        if is_process_alive(owner_pid) {
            continue;
        }
        let sibling_path = node_join(parent_path, name);
        if node_dirname(&sibling_path) != parent_path {
            continue;
        }
        if read_populated(&sibling_path) != Some(false) {
            continue;
        }
        remove(&sibling_path);
    }
}

#[cfg(unix)]
fn create_directory_0700(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;

    let mut builder = fs::DirBuilder::new();
    builder.mode(0o700).create(path)
}

#[cfg(not(unix))]
fn create_directory_0700(path: &Path) -> io::Result<()> {
    fs::create_dir(path)
}

#[cfg(unix)]
fn is_executable(metadata: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;

    metadata.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_metadata: &fs::Metadata) -> bool {
    true
}

#[cfg(unix)]
fn has_access(path: &Path, mask: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let metadata = fs::metadata(path)?;
    if metadata.permissions().mode() & mask == 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("permission denied: {}", path.display()),
        ));
    }
    Ok(())
}

#[cfg(not(unix))]
fn has_access(path: &Path, _mask: u32) -> io::Result<()> {
    fs::metadata(path).map(|_| ())
}

fn remove_linux_cgroup_directories(root: &Path) -> io::Result<()> {
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            remove_linux_cgroup_directories(&entry.path())?;
        }
    }
    fs::remove_dir(root)
}

fn sweep_stale_siblings_for_current_pid(parent_path: &str) {
    sweep_stale_linux_cgroup_siblings(parent_path, SweepStaleLinuxCgroupSiblingsOptions::default());
}

fn try_create_linux_cgroup_lease(
    current_relative: &str,
    mount: &Cgroup2Mount,
) -> Option<LinuxCgroupLease> {
    if !is_safe_cgroup_path(&mount.root) || !is_safe_cgroup_path(&mount.mount_point) {
        return None;
    }
    if !(mount.root == "/"
        || current_relative == mount.root
        || current_relative.starts_with(&format!("{}/", mount.root)))
    {
        return None;
    }
    let mount_relative = if mount.root == "/" {
        current_relative
    } else {
        current_relative.get(mount.root.len()..)?
    };
    let current_path = host_path::resolve(&mount.mount_point, &format!(".{mount_relative}"));
    let resolved_mount = host_path::resolve(&mount.mount_point, "");
    let resolved_mount_prefix = format!("{}{}", resolved_mount, host_path::sep());
    if current_path != resolved_mount && !current_path.starts_with(&resolved_mount_prefix) {
        return None;
    }
    sweep_stale_siblings_for_current_pid(&current_path);
    let child_name = format!("t3-acp-{}-{}", std::process::id(), Uuid::new_v4().simple());
    let child_path = host_path::join(&current_path, &child_name);
    let child_relative = if current_relative == "/" {
        format!("/{child_name}")
    } else {
        format!("{current_relative}/{child_name}")
    };
    if host_path::dirname(&child_path) != current_path {
        return None;
    }
    let create = || -> io::Result<()> {
        create_directory_0700(Path::new(&child_path))?;
        has_access(&Path::new(&child_path).join("cgroup.procs"), 0o222)?;
        has_access(&Path::new(&child_path).join("cgroup.kill"), 0o222)?;
        has_access(&Path::new(&child_path).join("cgroup.events"), 0o444)?;
        let cgroup_type = fs::read_to_string(Path::new(&child_path).join("cgroup.type"))?;
        if cgroup_type.trim() != "domain" {
            return Err(io::Error::other("ACP cgroup is not a domain cgroup"));
        }
        Ok(())
    };
    if create().is_err() {
        let _ = fs::remove_dir(&child_path);
        return None;
    }
    Some(LinuxCgroupLease {
        path: child_path,
        relative_path: child_relative,
    })
}

fn create_linux_cgroup_lease() -> Option<Box<dyn AcpLinuxCgroupLease>> {
    let current_relative = fs::read_to_string("/proc/self/cgroup")
        .ok()
        .and_then(|contents| parse_unified_cgroup_path(&contents));
    let mounts = fs::read_to_string("/proc/self/mountinfo")
        .ok()
        .map(|contents| parse_cgroup2_mounts(&contents))
        .unwrap_or_default();
    let current_relative = current_relative?;
    if !current_relative.starts_with('/') || mounts.is_empty() {
        return None;
    }
    if !is_safe_cgroup_path(&current_relative) {
        return None;
    }
    for mount in &mounts {
        if let Some(lease) = try_create_linux_cgroup_lease(&current_relative, mount) {
            return Some(Box::new(lease));
        }
    }
    None
}

fn has_errno(error: &io::Error, code: i32) -> bool {
    error.raw_os_error() == Some(code)
        || (code == ENOENT && error.kind() == io::ErrorKind::NotFound)
}

fn is_enoent(error: &io::Error) -> bool {
    has_errno(error, ENOENT)
}

fn termination_failure(
    lease_path: &str,
    action: &str,
    cause: impl Into<String>,
) -> AcpProcessGroupTerminationError {
    let mut error =
        AcpProcessGroupTerminationError::new(format!("Failed to {action} ACP cgroup {lease_path}"));
    error.cause = Some(cause.into());
    error
}

pub async fn terminate_linux_cgroup_lease(
    lease: &dyn AcpLinuxCgroupLease,
) -> Result<(), AcpProcessGroupTerminationError> {
    let path = lease.path().to_string();
    let mut last_removal_failure: Option<String> = None;
    for _ in 0..TERMINATION_ATTEMPTS {
        if !lease.exists() {
            return Ok(());
        }
        if let Err(cause) = lease.kill() {
            if !is_enoent(&cause) {
                return Err(termination_failure(&path, "kill", cause.to_string()));
            }
            if !lease.exists() {
                return Ok(());
            }
            tokio::time::sleep(TERMINATION_POLL_INTERVAL).await;
            continue;
        }
        match lease.populated() {
            Err(cause) => {
                if is_enoent(&cause) && !lease.exists() {
                    return Ok(());
                }
                if is_enoent(&cause) {
                    tokio::time::sleep(TERMINATION_POLL_INTERVAL).await;
                    continue;
                }
                return Err(termination_failure(
                    &path,
                    "read state for",
                    cause.to_string(),
                ));
            }
            Ok(true) => {
                last_removal_failure = None;
                tokio::time::sleep(TERMINATION_POLL_INTERVAL).await;
                continue;
            }
            Ok(false) => {}
        }
        match lease.remove() {
            Err(cause) => {
                if is_enoent(&cause) && !lease.exists() {
                    return Ok(());
                }
                if !is_enoent(&cause) && !has_errno(&cause, EBUSY) && !has_errno(&cause, ENOTEMPTY)
                {
                    return Err(termination_failure(&path, "remove", cause.to_string()));
                }
                last_removal_failure = Some(cause.to_string());
            }
            Ok(()) => {
                last_removal_failure = None;
            }
        }
        if !lease.exists() {
            return Ok(());
        }
        tokio::time::sleep(TERMINATION_POLL_INTERVAL).await;
    }
    if let Some(cause) = last_removal_failure {
        return Err(termination_failure(&path, "remove", cause));
    }
    Err(AcpProcessGroupTerminationError::new(format!(
        "ACP cgroup {path} remained present after cgroup cleanup"
    )))
}

fn node_join(left: &str, right: &str) -> String {
    host_path::join(left, right)
}

fn node_dirname(value: &str) -> String {
    host_path::dirname(value)
}

#[cfg(not(windows))]
mod host_path {
    use ortres_paths::normalize_posix_path;

    pub fn sep() -> char {
        '/'
    }

    pub fn delimiter() -> char {
        ':'
    }

    pub fn is_absolute(value: &str) -> bool {
        value.starts_with('/')
    }

    pub fn join(left: &str, right: &str) -> String {
        if left.is_empty() {
            return normalize_posix_path(right);
        }
        if right.is_empty() {
            return normalize_posix_path(left);
        }
        normalize_posix_path(&format!("{left}/{right}"))
    }

    pub fn resolve(base: &str, path: &str) -> String {
        let combined = if path.starts_with('/') {
            path.to_string()
        } else if base.starts_with('/') {
            format!("{base}/{path}")
        } else {
            let cwd = std::env::current_dir()
                .ok()
                .and_then(|path| path.to_str().map(str::to_string))
                .unwrap_or_else(|| "/".to_string());
            format!("{cwd}/{base}/{path}")
        };
        let normalized = normalize_posix_path(&combined);
        if normalized.len() > 1 && normalized.ends_with('/') {
            normalized.trim_end_matches('/').to_string()
        } else {
            normalized
        }
    }

    pub fn dirname(value: &str) -> String {
        if value.is_empty() {
            return ".".to_string();
        }
        let bytes = value.as_bytes();
        let has_root = bytes[0] == b'/';
        let mut end = None;
        let mut matched_slash = true;
        let mut index = bytes.len();
        while index > 1 {
            index -= 1;
            if bytes[index] == b'/' {
                if !matched_slash {
                    end = Some(index);
                    break;
                }
            } else {
                matched_slash = false;
            }
        }
        match end {
            None if has_root => "/".to_string(),
            None => ".".to_string(),
            Some(1) if has_root => "//".to_string(),
            Some(index) => value[..index].to_string(),
        }
    }
}

#[cfg(windows)]
mod host_path {
    use ortres_paths::normalize_win32_path;

    fn is_separator(byte: u8) -> bool {
        byte == b'/' || byte == b'\\'
    }

    fn has_drive_prefix(value: &str) -> bool {
        let bytes = value.as_bytes();
        bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
    }

    fn current_drive() -> String {
        std::env::current_dir()
            .ok()
            .and_then(|path| path.to_str().map(str::to_string))
            .filter(|path| has_drive_prefix(path))
            .map(|path| path[..2].to_string())
            .unwrap_or_else(|| "C:".to_string())
    }

    fn strip_trailing_separators(mut value: String) -> String {
        let bytes = value.as_bytes();
        let root_length = if bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && is_separator(bytes[2])
        {
            3
        } else if !bytes.is_empty() && is_separator(bytes[0]) {
            1
        } else {
            0
        };
        while value.len() > root_length
            && value
                .as_bytes()
                .last()
                .is_some_and(|byte| is_separator(*byte))
        {
            value.pop();
        }
        value
    }

    fn resolve_absolute(value: &str) -> String {
        let bytes = value.as_bytes();
        if has_drive_prefix(value) && bytes.get(2).is_some_and(|byte| is_separator(*byte)) {
            return strip_trailing_separators(normalize_win32_path(value));
        }
        if bytes.len() >= 2 && is_separator(bytes[0]) && is_separator(bytes[1]) {
            return strip_trailing_separators(normalize_win32_path(value));
        }
        let drive = current_drive();
        strip_trailing_separators(normalize_win32_path(&format!("{drive}{value}")))
    }

    pub fn sep() -> char {
        '\\'
    }

    pub fn delimiter() -> char {
        ';'
    }

    pub fn is_absolute(value: &str) -> bool {
        let bytes = value.as_bytes();
        if bytes.first().is_some_and(|byte| is_separator(*byte)) {
            return true;
        }
        bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && is_separator(bytes[2])
    }

    pub fn join(left: &str, right: &str) -> String {
        if left.is_empty() {
            return strip_trailing_separators(normalize_win32_path(right));
        }
        if right.is_empty() {
            return strip_trailing_separators(normalize_win32_path(left));
        }
        strip_trailing_separators(normalize_win32_path(&format!("{left}\\{right}")))
    }

    pub fn resolve(base: &str, path: &str) -> String {
        if is_absolute(path) {
            return resolve_absolute(path);
        }
        let resolved_base = if is_absolute(base) {
            resolve_absolute(base)
        } else {
            let cwd = std::env::current_dir()
                .ok()
                .and_then(|path| path.to_str().map(str::to_string))
                .unwrap_or_else(|| "C:\\".to_string());
            let resolved_cwd = resolve_absolute(&cwd);
            join(&resolved_cwd, base)
        };
        join(&resolved_base, path)
    }

    pub fn dirname(value: &str) -> String {
        if value.is_empty() {
            return ".".to_string();
        }
        let bytes = value.as_bytes();
        let root_length = if bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && is_separator(bytes[2])
        {
            3
        } else if bytes.first().is_some_and(|byte| is_separator(*byte)) {
            1
        } else {
            0
        };
        let mut end = bytes.len();
        while end > root_length && is_separator(bytes[end - 1]) {
            end -= 1;
        }
        if end <= root_length {
            return if root_length > 0 {
                value[..root_length].to_string()
            } else {
                ".".to_string()
            };
        }
        let trimmed = &value[..end];
        if let Some(index) = trimmed[root_length..].rfind(['/', '\\']) {
            let directory_end = root_length + index;
            if directory_end == root_length {
                return value[..root_length].to_string();
            }
            return value[..directory_end].to_string();
        }
        if root_length > 0 {
            value[..root_length].to_string()
        } else {
            ".".to_string()
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct MockLease {
        path: String,
        relative_path: String,
        exists: bool,
        populated: Result<bool, io::Error>,
        kill_error: Option<io::Error>,
        remove_error: Option<io::Error>,
        remove_calls: AtomicUsize,
    }

    impl Default for MockLease {
        fn default() -> Self {
            Self {
                path: "/sys/fs/cgroup/demo".to_string(),
                relative_path: "/demo".to_string(),
                exists: false,
                populated: Ok(false),
                kill_error: None,
                remove_error: None,
                remove_calls: AtomicUsize::new(0),
            }
        }
    }

    impl AcpLinuxCgroupLease for MockLease {
        fn contains(&self, _pid: i64) -> bool {
            false
        }

        fn exists(&self) -> bool {
            self.exists
        }

        fn path(&self) -> &str {
            &self.path
        }

        fn relative_path(&self) -> &str {
            &self.relative_path
        }

        fn kill(&self) -> io::Result<()> {
            match &self.kill_error {
                Some(error) => Err(io::Error::new(error.kind(), error.to_string())),
                None => Ok(()),
            }
        }

        fn populated(&self) -> io::Result<bool> {
            match &self.populated {
                Ok(populated) => Ok(*populated),
                Err(error) => Err(io::Error::new(error.kind(), error.to_string())),
            }
        }

        fn remove(&self) -> io::Result<()> {
            self.remove_calls.fetch_add(1, Ordering::SeqCst);
            match &self.remove_error {
                Some(error) => Err(io::Error::new(error.kind(), error.to_string())),
                None => Ok(()),
            }
        }
    }

    #[test]
    fn parses_unified_cgroup_paths() {
        assert_eq!(
            parse_unified_cgroup_path("0::/user.slice/app.scope\n"),
            Some("/user.slice/app.scope".to_string())
        );
        assert_eq!(
            parse_unified_cgroup_path("0::/user.slice/app.scope\r\n"),
            Some("/user.slice/app.scope".to_string())
        );
        assert_eq!(parse_unified_cgroup_path("1::/init\n"), None);
        assert_eq!(parse_unified_cgroup_path("0::/one\n0::/two\n"), None);
        assert_eq!(parse_unified_cgroup_path("0::/\n"), Some("/".to_string()));
    }

    #[test]
    fn validates_safe_cgroup_paths() {
        assert!(is_safe_cgroup_path("/user.slice/app.scope"));
        assert!(is_safe_cgroup_path("/"));
        assert!(!is_safe_cgroup_path("user.slice/app.scope"));
        assert!(!is_safe_cgroup_path("/user.slice/../escape"));
        assert!(!is_safe_cgroup_path("/user.slice/app.scope (deleted)"));
        assert!(!is_safe_cgroup_path("/user.slice//app.scope"));
    }

    #[test]
    fn decodes_and_parses_cgroup2_mounts() {
        assert_eq!(
            decode_mount_info_path("/sys/fs/user\\040mount"),
            "/sys/fs/user mount"
        );
        let mounts = parse_cgroup2_mounts(
            "42 31 0:37 /user.slice /sys/fs/cgroup/user\\040mount rw - cgroup2 cgroup2 rw\n",
        );
        assert_eq!(
            mounts,
            vec![Cgroup2Mount {
                mount_point: "/sys/fs/cgroup/user mount".to_string(),
                root: "/user.slice".to_string(),
            }]
        );
        assert!(
            parse_cgroup2_mounts("42 31 0:37 / /sys/fs/cgroup rw - tmpfs tmpfs rw\n").is_empty()
        );
        let mounts = parse_cgroup2_mounts(
            "41 31 0:36 /other /sys/fs/cgroup/other rw - cgroup2 cgroup2 rw\n\
             42 31 0:37 /user.slice /sys/fs/cgroup/user rw - cgroup2 cgroup2 rw\n",
        );
        assert_eq!(mounts.len(), 2);
    }

    #[test]
    fn parses_populated_state_without_accepting_crlf() {
        assert_eq!(parse_cgroup_populated("populated 0\n"), Some(false));
        assert_eq!(parse_cgroup_populated("populated 1\n"), Some(true));
        assert_eq!(parse_cgroup_populated("populated 0\r\n"), None);
        assert_eq!(
            parse_cgroup_populated("name=foo\npopulated 1\n"),
            Some(true)
        );
        assert_eq!(parse_cgroup_populated("nope"), None);
    }

    #[test]
    fn wraps_command_exactly() {
        let lease = MockLease {
            path: "/sys/fs/cgroup/demo".to_string(),
            relative_path: "/demo".to_string(),
            ..MockLease::default()
        };
        let wrapped = wrap_command_for_linux_cgroup(
            &lease,
            "/opt/Ortres App/node",
            &["--flag".to_string(), "arg with space".to_string()],
        );
        assert_eq!(wrapped.command, "/bin/sh");
        assert_eq!(wrapped.args[0], "-c");
        assert_eq!(wrapped.args[2], "t3-acp-cgroup-wrapper");
        assert_eq!(wrapped.args[3], "/sys/fs/cgroup/demo");
        assert_eq!(wrapped.args[4], "/demo");
        assert_eq!(wrapped.args[5], "/opt/Ortres App/node");
        assert_eq!(wrapped.args[6], "--flag");
        assert_eq!(wrapped.args[7], "arg with space");
        let script = &wrapped.args[1];
        for line in [
            "lease_path=$1; expected=$2; shift 2",
            RAISE_OOM_SCORE_LINE,
            r#"printf "%s\n" "$$" > "$lease_path/cgroup.procs" || exit 125"#,
            "actual=",
            "while IFS= read -r line; do",
            r#"  case "$line" in 0::*) [ -z "$actual" ] || exit 126; actual=${line#0::};; esac"#,
            "done < /proc/self/cgroup || exit 125",
            r#"[ "$actual" = "$expected" ] || exit 126"#,
            "unset ELECTRON_RUN_AS_NODE T3_ACP_CGROUP_WRAPPER",
            "trap 'exit 125' 0",
            r#"[ -f "$1" ] && [ -x "$1" ] || { printf "%s: %s: not an executable file\n" "$0" "$1" >&2; exit 125; }"#,
            r#"exec "$@""#,
        ] {
            assert!(script.split('\n').any(|script_line| script_line == line));
        }
    }

    #[test]
    fn resolves_target_command_from_path_and_cwd() {
        let scratch = tempfile::tempdir().unwrap();
        let scratch_path = scratch.path().to_string_lossy().to_string();
        let command = scratch.path().join("grok");
        fs::write(&command, "").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut permissions = fs::metadata(&command).unwrap().permissions();
            permissions.set_mode(0o755);
            fs::set_permissions(&command, permissions).unwrap();
        }
        let mut environment = HashMap::new();
        environment.insert("PATH".to_string(), scratch_path.clone());
        assert_eq!(
            resolve_linux_cgroup_target_command("grok", &scratch_path, &environment),
            Some(command.to_string_lossy().to_string())
        );
        environment.insert("PATH".to_string(), String::new());
        assert!(resolve_linux_cgroup_target_command("grok", &scratch_path, &environment).is_some());
        environment.remove("PATH");
        if cfg!(target_os = "linux") {
            assert_eq!(
                resolve_linux_cgroup_target_command("grok", &scratch_path, &environment),
                None
            );
        }
        let directory = scratch.path().join("directory-bin").join("grok");
        fs::create_dir_all(&directory).unwrap();
        let valid = scratch.path().join("valid-bin");
        fs::create_dir_all(&valid).unwrap();
        let valid_command = valid.join("grok");
        fs::write(&valid_command, "").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut permissions = fs::metadata(&valid_command).unwrap().permissions();
            permissions.set_mode(0o755);
            fs::set_permissions(&valid_command, permissions).unwrap();
        }
        environment.insert(
            "PATH".to_string(),
            format!(
                "directory-bin{delimiter}valid-bin",
                delimiter = host_path::delimiter()
            ),
        );
        assert_eq!(
            resolve_linux_cgroup_target_command("grok", &scratch_path, &environment),
            Some(valid_command.to_string_lossy().to_string())
        );
    }

    #[test]
    fn parses_stale_lease_owner_pid_only_with_trailing_hyphen() {
        assert_eq!(stale_lease_owner_pid("t3-acp-123-abc"), Some(123));
        assert_eq!(stale_lease_owner_pid("t3-acp-123-"), Some(123));
        assert_eq!(stale_lease_owner_pid("t3-acp-123"), None);
        assert_eq!(stale_lease_owner_pid("t3-acp-x-abc"), None);
    }

    #[test]
    fn sweeps_only_empty_leases_owned_by_dead_pids() {
        let scratch = tempfile::tempdir().unwrap();
        let parent = scratch.path().join("parent");
        fs::create_dir(&parent).unwrap();
        let dead_pid = 2_147_483_646_i64;
        let live_foreign_pid = 2_147_483_645_i64;
        let current_pid = 12345_i64;
        let stale = parent.join(format!("t3-acp-{dead_pid}-aaaa"));
        let current = parent.join(format!("t3-acp-{current_pid}-bbbb"));
        let live = parent.join(format!("t3-acp-{live_foreign_pid}-cccc"));
        let populated = parent.join(format!("t3-acp-{dead_pid}-dddd"));
        let unrelated = parent.join("other-lease");
        for path in [&stale, &current, &live, &populated, &unrelated] {
            fs::create_dir(path).unwrap();
        }
        let populated_by_path = RefCell::new(HashMap::from([
            (stale.to_string_lossy().to_string(), Some(false)),
            (current.to_string_lossy().to_string(), Some(false)),
            (live.to_string_lossy().to_string(), Some(false)),
            (populated.to_string_lossy().to_string(), Some(true)),
            (unrelated.to_string_lossy().to_string(), Some(false)),
        ]));
        let remove = |path: &str| {
            let _ = fs::remove_dir(path);
        };
        let is_alive = |pid: i64| pid == current_pid || pid == live_foreign_pid;
        let read_populated = |path: &str| -> Option<bool> {
            populated_by_path.borrow().get(path).copied().flatten()
        };
        sweep_stale_linux_cgroup_siblings(
            &parent.to_string_lossy(),
            SweepStaleLinuxCgroupSiblingsOptions {
                current_pid: Some(current_pid),
                is_process_alive: Some(&is_alive),
                read_populated: Some(&read_populated),
                remove: Some(&remove),
            },
        );
        assert!(!stale.exists());
        assert!(current.exists());
        assert!(live.exists());
        assert!(populated.exists());
        assert!(unrelated.exists());
    }

    #[tokio::test]
    async fn terminates_absent_lease_without_removal() {
        let lease = MockLease::default();
        assert!(terminate_linux_cgroup_lease(&lease).await.is_ok());
        assert_eq!(lease.remove_calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn reports_non_enoent_kill_failure() {
        let lease = MockLease {
            exists: true,
            kill_error: Some(io::Error::from_raw_os_error(13)),
            ..MockLease::default()
        };
        let error = terminate_linux_cgroup_lease(&lease).await.unwrap_err();
        assert_eq!(
            error.detail,
            "Failed to kill ACP cgroup /sys/fs/cgroup/demo"
        );
        assert!(error.cause.is_some());
    }

    #[tokio::test]
    async fn reports_remove_busy_failure_after_deadline() {
        let lease = MockLease {
            exists: true,
            populated: Ok(false),
            remove_error: Some(io::Error::from_raw_os_error(EBUSY)),
            ..MockLease::default()
        };
        let error = terminate_linux_cgroup_lease(&lease).await.unwrap_err();
        assert_eq!(
            error.detail,
            "Failed to remove ACP cgroup /sys/fs/cgroup/demo"
        );
        assert!(error.cause.is_some());
    }
}

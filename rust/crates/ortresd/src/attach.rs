//! `ortresd --attach`: front a Node server that another process starts, so
//! that process keeps the file descriptors it hands Node (the desktop's
//! bootstrap fd3 and host channels fd4–7, apps/desktop/src/backend/
//! DesktopBackendManager.ts), which ortresd cannot pass on itself.
//!
//! The protocol, all on ortresd's stdio:
//! 1. ortresd prints one [`Header`] line on stdout. The parent starts Node with
//!    `ORTRES_SIDECAR_PORT`, `ORTRES_SIDECAR_SECRET` and `ORTRES_ORTRESD_URL`
//!    set from it. The secret is made here and travels only on this pipe. The
//!    line also carries [`version`], which the parent compares with the version
//!    it expects and, on a mismatch, stops ortresd and runs Node alone.
//! 2. The parent writes Node's stdout lines to ortresd's stdin. ortresd skips
//!    them until the `ORTRES_SIDECAR_LISTEN` line ([`read_listen`]).
//! 3. ortresd binds the public port and prints a [`READY_LINE`] line.
//! 4. ortresd serves until its stdin closes, then exits 0.
//!
//! Failures the parent falls back from (by running Node alone) exit with the
//! codes on [`Error::exit_code`]; any other failure exits 1.

use crate::sidecar::Listen;
use serde_json::json;
use std::fmt;
use tokio::io::{AsyncBufRead, Lines};

/// The first argument that selects attach mode; it takes no other argument.
pub const FLAG: &str = "--attach";
const HEADER_LINE: &str = "ORTRESD_ATTACH ";
/// Printed once the public listeners are bound: `ORTRESD_READY {"port":p}`.
pub const READY_LINE: &str = "ORTRESD_READY ";

pub const EXIT_USAGE: i32 = 64;
pub const EXIT_MTLS: i32 = 65;
pub const EXIT_BIND: i32 = 66;

/// Git short SHA a release build may set at compile time; plain builds leave it unset.
const GIT_SHA_ENV: Option<&str> = option_env!("ORTRESD_GIT_SHA");

/// This binary's version on the attach line: the crate version, plus
/// `+<sha>` (semver build metadata) when the build set `ORTRESD_GIT_SHA`.
pub fn version() -> String {
    version_from(env!("CARGO_PKG_VERSION"), GIT_SHA_ENV)
}

fn version_from(package: &str, git_sha: Option<&str>) -> String {
    match git_sha.map(str::trim).filter(|sha| !sha.is_empty()) {
        Some(sha) => format!("{package}+{sha}"),
        None => package.to_string(),
    }
}

/// What the parent passes to Node so it serves behind this ortresd.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    pub internal_port: u16,
    pub ortresd_url: String,
    pub secret: String,
}

impl Header {
    pub fn line(&self) -> String {
        let body = json!({
            "internalPort": self.internal_port,
            "ortresdUrl": self.ortresd_url,
            "secret": self.secret,
            "version": version(),
        });
        format!("{HEADER_LINE}{body}")
    }

    /// The desktop reads this line in TypeScript; Rust only checks the format.
    #[cfg(test)]
    pub fn parse(line: &str) -> Option<Self> {
        let value: serde_json::Value =
            serde_json::from_str(line.strip_prefix(HEADER_LINE)?).ok()?;
        Some(Self {
            internal_port: u16::try_from(value.get("internalPort")?.as_u64()?).ok()?,
            ortresd_url: value.get("ortresdUrl")?.as_str()?.to_string(),
            secret: value.get("secret")?.as_str()?.to_string(),
        })
    }
}

pub fn ready_line(port: u16) -> String {
    format!("{READY_LINE}{}", json!({ "port": port }))
}

#[derive(Debug)]
pub enum Error {
    /// `--attach` came with other arguments.
    Usage,
    /// Node serves local mTLS, which ortresd cannot front yet.
    Mtls,
    /// The public port could not be bound; the message names the address.
    Bind(String),
    /// stdin closed before Node reported its listener.
    NoListen,
    Io(std::io::Error),
}

impl Error {
    pub fn exit_code(&self) -> i32 {
        match self {
            Self::Usage => EXIT_USAGE,
            Self::Mtls => EXIT_MTLS,
            Self::Bind(_) => EXIT_BIND,
            Self::NoListen | Self::Io(_) => 1,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usage => write!(f, "usage: ortresd {FLAG} (no other arguments)"),
            Self::Mtls => write!(
                f,
                "ortresd cannot serve local mTLS yet; run the Node server directly"
            ),
            Self::Bind(message) => f.write_str(message),
            Self::NoListen => write!(
                f,
                "stdin closed before the Node server reported its listener"
            ),
            Self::Io(error) => write!(f, "could not read stdin: {error}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

/// Whether the arguments select attach mode: `None` for the default mode,
/// which keeps every argument as it is today.
pub fn requested(args: &[String]) -> Option<Result<(), Error>> {
    match args {
        [first, rest @ ..] if first == FLAG => Some(if rest.is_empty() {
            Ok(())
        } else {
            Err(Error::Usage)
        }),
        _ => None,
    }
}

/// Reads lines until Node's listen line, skipping the rest of its output.
pub async fn read_listen<R: AsyncBufRead + Unpin>(lines: &mut Lines<R>) -> Result<Listen, Error> {
    loop {
        let Some(line) = lines.next_line().await.map_err(Error::Io)? else {
            return Err(Error::NoListen);
        };
        if let Some(listen) = Listen::parse(line.trim_end_matches('\r')) {
            if listen.mtls {
                return Err(Error::Mtls);
            }
            return Ok(listen);
        }
    }
}

/// Resolves when the parent closes ortresd's stdin (or it fails), discarding
/// whatever Node prints after its listen line.
pub async fn until_closed<R: AsyncBufRead + Unpin>(lines: &mut Lines<R>) {
    while let Ok(Some(_)) = lines.next_line().await {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncBufReadExt;

    const LISTEN: &str = r#"ORTRES_SIDECAR_LISTEN {"host":"127.0.0.1","port":3773,"privateNetworkOnly":false,"mtls":false,"homeDir":"/h","stateDir":"/h/u","secretsDir":"/h/u/secrets","mtlsDir":"/h/u/mtls","dbPath":"/h/u/statev2.sqlite","migrationHead":144,"gitCommand":null,"collationLocale":"en-US","managedPolicy":false,"marketplaceLibraryDir":"/h/library","marketplaceCatalog":null}"#;

    fn lines(input: &str) -> Lines<&[u8]> {
        input.as_bytes().lines()
    }

    #[test]
    fn attach_header_round_trips() {
        let header = Header {
            internal_port: 51234,
            ortresd_url: "ws://127.0.0.1:51235/internal".into(),
            secret: "ab".repeat(32),
        };
        let line = header.line();
        assert!(line.starts_with("ORTRESD_ATTACH {\"internalPort\":51234,"));
        assert_eq!(Header::parse(&line), Some(header));
        assert_eq!(
            Header::parse(
                r#"ORTRESD_ATTACH {"internalPort":1,"ortresdUrl":"ws://x","secret":"s"}"#
            ),
            Some(Header {
                internal_port: 1,
                ortresd_url: "ws://x".into(),
                secret: "s".into(),
            })
        );
        assert_eq!(
            Header::parse(r#"ORTRESD_ATTACH {"internalPort":70000,"ortresdUrl":"u","secret":"s"}"#),
            None
        );
        assert_eq!(Header::parse(LISTEN), None);
        assert_eq!(ready_line(3773), r#"ORTRESD_READY {"port":3773}"#);
    }

    #[test]
    fn attach_line_carries_the_version() {
        let header = Header {
            internal_port: 1,
            ortresd_url: "ws://127.0.0.1:2/internal".into(),
            secret: "ab".repeat(32),
        };
        let value: serde_json::Value = header
            .line()
            .strip_prefix(HEADER_LINE)
            .and_then(|body| serde_json::from_str(body).ok())
            .unwrap_or_default();
        assert_eq!(
            value.get("version").and_then(|v| v.as_str()),
            Some(version().as_str())
        );
        assert!(version().starts_with(env!("CARGO_PKG_VERSION")));
        assert_eq!(version_from("0.1.0", None), "0.1.0");
        assert_eq!(version_from("0.1.0", Some(" ")), "0.1.0");
        assert_eq!(version_from("0.1.0", Some("abc1234")), "0.1.0+abc1234");
    }

    #[test]
    fn attach_mode_is_only_the_first_argument_alone() {
        let args = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(requested(&args(&[])).is_none());
        assert!(requested(&args(&["--node", "n", "--attach"])).is_none());
        assert!(matches!(requested(&args(&["--attach"])), Some(Ok(()))));
        let usage = requested(&args(&["--attach", "--node", "n"]));
        assert!(matches!(&usage, Some(Err(error)) if error.exit_code() == 64));
    }

    #[tokio::test]
    async fn attach_ignores_lines_before_the_listen_line() {
        let input = format!("booting\r\npairingUrl: http://x\r\n{LISTEN}\r\nafter\n");
        let mut lines = lines(&input);
        let listen = read_listen(&mut lines).await.map_err(|e| e.to_string());
        assert_eq!(
            listen.map(|l| (l.host, l.port)),
            Ok((Some("127.0.0.1".into()), 3773))
        );
        assert_eq!(
            lines.next_line().await.ok().flatten().as_deref(),
            Some("after")
        );
    }

    #[tokio::test]
    async fn attach_refuses_mtls_with_exit_65() {
        let input = LISTEN.replace(r#""mtls":false"#, r#""mtls":true"#);
        let error = read_listen(&mut lines(&input)).await.err();
        assert!(matches!(error, Some(Error::Mtls)));
        assert_eq!(error.map(|e| e.exit_code()), Some(65));
        assert_eq!(Error::Bind("x".into()).exit_code(), 66);
    }

    #[tokio::test]
    async fn attach_fails_when_stdin_closes_before_the_listen_line() {
        let error = read_listen(&mut lines("booting\nstill booting\n"))
            .await
            .err();
        assert!(matches!(error, Some(Error::NoListen)));
        assert_eq!(error.map(|e| e.exit_code()), Some(1));
    }
}

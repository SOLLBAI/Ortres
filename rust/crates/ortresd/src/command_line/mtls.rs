//! Port of `apps/server/src/cli/mtls.ts`.

use std::path::Path;

use jiff::Timestamp;
use ortres_shared::js_text::js_trim;
use serde_json::json;

use super::Failure;
use super::home::{Home, Host};
use super::parse::Invocation;
use super::sign_in::millis;
use crate::auth_mtls_pki::ensure_local_mtls_pki::{
    EnsureLocalMtlsPkiHost, EnsureLocalMtlsPkiInput, ensure_local_mtls_pki,
};
use crate::auth_mtls_pki::issue_mtls_client_certificate::{
    IssueClientInput, IssueDeps, issue_mtls_client_certificate, list_mtls_client_certificates,
    revoke_mtls_client_certificate,
};
use crate::auth_mtls_pki::x509_certificate::X509Certificate;
use crate::auth_mtls_pki::{MtlsClientRecord, MtlsPkiError, resolve_mtls_paths};

fn failure(error: MtlsPkiError) -> Failure {
    Failure::from(error.message())
}

fn has_expired(client: &MtlsClientRecord, now: Timestamp) -> bool {
    let expires_at = client.expires_at.parse::<Timestamp>();
    expires_at.is_ok_and(|expires_at| expires_at <= now)
}

/// What stdout shows, before the line break that ends it.
pub async fn answer(invocation: &Invocation, host: &Host, home: &Home) -> Result<String, Failure> {
    let folder = home.state_dir.join("mtls").to_string_lossy().into_owned();
    let is_json = invocation.is_on("json");
    match invocation.path[..] {
        [_, _, "init"] => init(invocation, &folder, is_json),
        [_, _, "issue"] => issue(invocation, host, &folder, is_json).await,
        [_, _, "list"] => list(&folder, is_json),
        [_, _, "revoke"] => {
            let identifier = invocation.argument(0);
            let now = format!("{:.3}", Timestamp::now());
            let revoked = revoke_mtls_client_certificate(&folder, identifier, &now);
            Ok(match revoked.map_err(failure)? {
                Some(client) => format!(
                    "Revoked local mTLS client certificate {} ({}).",
                    client.id, client.label
                ),
                None => {
                    format!("No active local mTLS client certificate matched {identifier}.")
                }
            })
        }
        [_, _, "status"] => status(&folder, is_json),
        _ => Err(Failure::from("This command is not here.".to_owned())),
    }
}

fn init(invocation: &Invocation, folder: &str, is_json: bool) -> Result<String, Failure> {
    let names = invocation.flag("san").unwrap_or_default().split(',');
    let names: Vec<_> = names.map(js_trim).filter(|name| !name.is_empty()).collect();
    let input = EnsureLocalMtlsPkiInput {
        mtls_dir: folder,
        environment_id: None,
        extra_sans: &names,
        force_regenerate: invocation.is_on("force"),
    };
    let made = ensure_local_mtls_pki(&EnsureLocalMtlsPkiHost::live(), &input).map_err(failure)?;
    if is_json {
        let shown = json!({
            "mtlsDir": made.paths.dir,
            "caCertPath": made.paths.ca_cert_path,
            "caFingerprint256": made.ca_fingerprint256,
            "serverCertPath": made.paths.server_cert_path,
            "serverFingerprint256": made.server_fingerprint256,
            "serverExpiresAt": made.server_expires_at,
            "sans": made.sans,
        });
        return Ok(shown.to_string());
    }
    let lines = [
        "Local mTLS PKI is ready.".to_owned(),
        format!("CA certificate:     {}", made.paths.ca_cert_path),
        format!("CA SHA-256:         {}", made.ca_fingerprint256),
        format!("Server certificate: {}", made.paths.server_cert_path),
        format!("Server SHA-256:     {}", made.server_fingerprint256),
        format!("Server expires:     {}", made.server_expires_at),
        format!("Server SANs:        {}", made.sans.join(", ")),
        String::new(),
        "Start the server with `t3 serve --mtls` (or `t3 serve --lan --mtls`).".to_owned(),
        "Issue a client cert with `t3 auth mtls issue --label <device>`.".to_owned(),
    ];
    Ok(lines.join("\n"))
}

async fn issue(
    invocation: &Invocation,
    host: &Host,
    folder: &str,
    is_json: bool,
) -> Result<String, Failure> {
    let out_dir = invocation.flag("out-dir").map(|path| host.absolute(path));
    let ttl_ms = millis(invocation.duration("ttl")).and_then(|ttl| i64::try_from(ttl).ok());
    let input = IssueClientInput {
        mtls_dir: folder,
        label: invocation.flag("label").unwrap_or("client"),
        ttl_ms,
        out_dir: out_dir.as_deref(),
        environment_id: None,
    };
    let issued = issue_mtls_client_certificate(&IssueDeps::live(), &input).await;
    let issued = issued.map_err(failure)?;
    let (cert, key, ca) = (&issued.cert_path, &issued.key_path, &issued.ca_cert_path);
    let client = &issued.record;
    if is_json {
        let shown = json!({
            "client": client,
            "certPath": cert,
            "keyPath": key,
            "caCertPath": ca,
        });
        return Ok(shown.to_string());
    }
    let lines = [
        format!(
            "Issued local mTLS client certificate: {} ({})",
            client.id, client.label
        ),
        format!("Serial:         {}", client.serial_number),
        format!("SHA-256:        {}", client.fingerprint256),
        format!("Expires:        {}", client.expires_at),
        format!("Client cert:    {cert}"),
        format!("Client key:     {key}"),
        format!("CA cert:        {ca}"),
        String::new(),
        "Example curl:".to_owned(),
        format!(
            r#"  curl --cacert "{ca}" --cert "{cert}" --key "{key}" https://127.0.0.1:3773/api/auth/descriptor"#
        ),
    ];
    Ok(lines.join("\n"))
}

fn list(folder: &str, is_json: bool) -> Result<String, Failure> {
    let clients = list_mtls_client_certificates(folder)?;
    if is_json {
        return Ok(json!({ "clients": clients }).to_string());
    }
    if clients.is_empty() {
        return Ok("No local mTLS client certificates have been issued.".to_owned());
    }
    let now = Timestamp::now();
    let lines = clients.iter().map(|client| {
        let status = match &client.revoked_at {
            Some(revoked_at) => format!("revoked ({revoked_at})"),
            None if has_expired(client, now) => "expired".to_owned(),
            None => "active".to_owned(),
        };
        format!(
            "{}  {}  [{status}]  expires={}  sha256={}",
            client.id, client.label, client.expires_at, client.fingerprint256
        )
    });
    Ok(lines.collect::<Vec<_>>().join("\n"))
}

/// `None` when either certificate is missing.
fn certificates(ca: &str, server: &str) -> Result<Option<[X509Certificate; 2]>, Failure> {
    if !Path::new(ca).exists() || !Path::new(server).exists() {
        return Ok(None);
    }
    let read = |path: &str| {
        let pem = std::fs::read_to_string(path).map_err(|error| error.to_string());
        let certificate = pem.and_then(|pem| X509Certificate::from_pem(&pem));
        certificate.map_err(|error| Failure::from(format!("Could not read {path}: {error}")))
    };
    Ok(Some([read(ca)?, read(server)?]))
}

fn status(folder: &str, is_json: bool) -> Result<String, Failure> {
    let paths = resolve_mtls_paths(folder);
    let clients = list_mtls_client_certificates(folder)?;
    let now = Timestamp::now();
    let total = clients.len();
    let revoked = clients
        .iter()
        .filter(|client| client.revoked_at.is_some())
        .count();
    let active = clients
        .iter()
        .filter(|client| client.revoked_at.is_none() && !has_expired(client, now))
        .count();
    let read = certificates(&paths.ca_cert_path, &paths.server_cert_path)?;
    let known = read.as_ref().map(|[ca, server]| {
        let expires_at = server.valid_to().map(|time| format!("{time:.3}"));
        (
            &ca.fingerprint256,
            &server.fingerprint256,
            expires_at.unwrap_or_default(),
        )
    });
    if is_json {
        let shown = json!({
            "initialized": known.is_some(),
            "mtlsDir": paths.dir,
            "caCertPath": paths.ca_cert_path,
            "caFingerprint256": known.as_ref().map(|(ca, ..)| ca),
            "serverCertPath": paths.server_cert_path,
            "serverFingerprint256": known.as_ref().map(|(_, server, _)| server),
            "serverExpiresAt": known.as_ref().map(|(.., expires_at)| expires_at),
            "totalClients": total,
            "activeClients": active,
            "revokedClients": revoked,
        });
        return Ok(shown.to_string());
    }
    let Some((ca, server, expires_at)) = known else {
        return Ok(format!(
            "Local mTLS PKI is not initialized ({}). Run `t3 auth mtls init` or start with `t3 serve --mtls`.",
            paths.dir
        ));
    };
    let lines = [
        "Local mTLS status: initialized".to_owned(),
        format!("Directory:      {}", paths.dir),
        format!("CA SHA-256:     {ca}"),
        format!("Server SHA-256: {server}"),
        format!("Server expires: {expires_at}"),
        format!("Clients:        {active} active, {revoked} revoked ({total} total)"),
    ];
    Ok(lines.join("\n"))
}

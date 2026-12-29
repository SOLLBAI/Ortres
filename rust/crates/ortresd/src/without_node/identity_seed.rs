//! The server's E2EE identity key, which `apps/server/src/auth/ServerE2eeIdentity.ts` makes on
//! first use. Clients pin it, so a seed that is there is never replaced, not even a broken one.

use anyhow::{Context, bail};

use crate::auth_server_secret_store::{SecretStoreError, ServerSecretStore};
use crate::server_config_parts::IDENTITY_SECRET_NAME;

const SEED_BYTES: usize = 32;

/// Makes the seed where there is none. The caller holds the server's ownership lock, as Node does
/// when it makes one; `create` refuses a name that another process took all the same.
pub fn ensure(secrets: &ServerSecretStore) -> anyhow::Result<()> {
    if usable(secrets)? {
        return Ok(());
    }
    let mut seed = [0_u8; SEED_BYTES];
    getrandom::fill(&mut seed)
        .map_err(|error| anyhow::anyhow!("no random bytes for the identity key: {error}"))?;
    match secrets.create(IDENTITY_SECRET_NAME, &seed) {
        Err(error) if error.is_secret_already_exists() => {
            if !usable(secrets)? {
                bail!("the identity key was removed while the server started");
            }
            Ok(())
        }
        created => created.map_err(failed),
    }
}

/// False where there is no seed.
fn usable(secrets: &ServerSecretStore) -> anyhow::Result<bool> {
    let seed = secrets.get(IDENTITY_SECRET_NAME).map_err(failed)?;
    match seed.map(|seed| seed.len()) {
        None => Ok(false),
        Some(SEED_BYTES) => Ok(true),
        Some(bytes) => bail!(
            "the server's identity key {IDENTITY_SECRET_NAME}.bin in {} holds {bytes} bytes instead of {SEED_BYTES}. It was not changed. Restore it from a backup, or remove it to have a new one made, which clients then have to verify again",
            secrets.directory().display()
        ),
    }
}

fn failed(error: SecretStoreError) -> anyhow::Error {
    let cause = error.cause().unwrap_or_default().to_owned();
    anyhow::Error::msg(cause).context(error)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::path::Path;
    use std::sync::Barrier;

    use pretty_assertions::assert_eq;
    use serde_json::Value;

    use super::*;

    const NODE: &str = include_str!("../../../../fixtures/golden/without_node/node.json");

    fn names(directory: &Path) -> Vec<String> {
        std::fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect()
    }

    /// Node replaces an empty file, which older builds could leave; here it is kept like every
    /// other broken one.
    #[test]
    fn makes_and_keeps_the_seed_as_node_does() {
        let node: Value = serde_json::from_str(NODE).unwrap();
        for case in node["identities"].as_array().unwrap() {
            let home = tempfile::tempdir().unwrap();
            let directory = home.path().join("secrets");
            let secrets = ServerSecretStore::open(&directory).unwrap();
            let file = directory.join(format!("{IDENTITY_SECRET_NAME}.bin"));
            let found = case["found"].as_u64();
            let before = found.map(|bytes| vec![7; usize::try_from(bytes).unwrap()]);
            if let Some(before) = &before {
                std::fs::write(&file, before).unwrap();
            }

            let made = ensure(&secrets);
            let after = std::fs::read(&file).unwrap();
            if let Some(before) = before {
                assert_eq!(after, before, "{case}");
            }
            assert_eq!(serde_json::json!(names(&directory)), case["files"]);
            if found == Some(0) {
                assert!(made.is_err());
                continue;
            }
            assert_eq!(made.is_ok(), case["loads"] == true, "{case}");
            assert_eq!(after.len() as u64, case["bytes"].as_u64().unwrap());
            ensure(&secrets).ok();
            assert_eq!(std::fs::read(&file).unwrap(), after);
        }
    }

    #[cfg(unix)]
    #[test]
    fn keeps_the_seed_to_its_owner() {
        use std::os::unix::fs::PermissionsExt as _;
        let home = tempfile::tempdir().unwrap();
        let directory = home.path().join("secrets");
        ensure(&ServerSecretStore::open(&directory).unwrap()).unwrap();
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&directory), 0o700);
        let file = directory.join(format!("{IDENTITY_SECRET_NAME}.bin"));
        assert_eq!(mode(&file), 0o600);
    }

    #[test]
    fn servers_that_start_together_share_one_seed() {
        let home = tempfile::tempdir().unwrap();
        let directory = home.path().join("secrets");
        let together = Barrier::new(8);
        let seeds: Vec<Vec<u8>> = std::thread::scope(|scope| {
            let starts: Vec<_> = (0..8)
                .map(|_| {
                    scope.spawn(|| {
                        let secrets = ServerSecretStore::open(&directory).unwrap();
                        together.wait();
                        ensure(&secrets).unwrap();
                        secrets.get(IDENTITY_SECRET_NAME).unwrap().unwrap()
                    })
                })
                .collect();
            starts
                .into_iter()
                .map(|start| start.join().unwrap())
                .collect()
        });
        assert!(seeds.iter().all(|seed| *seed == seeds[0]));
    }

    #[test]
    fn names_no_seed_byte_in_its_error() {
        let home = tempfile::tempdir().unwrap();
        let secrets = ServerSecretStore::open(home.path()).unwrap();
        let file = home.path().join(format!("{IDENTITY_SECRET_NAME}.bin"));
        std::fs::write(file, b"not-a-seed").unwrap();
        let error = format!("{:?}", ensure(&secrets).unwrap_err());
        assert!(error.contains("10 bytes") && !error.contains("not-a-seed"));
    }
}

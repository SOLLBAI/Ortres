#![allow(dead_code)]

//! Server secret store, ported from `apps/server/src/auth/ServerSecretStore.ts` (#1441).
//!
//! A secret is `<secretsDir>/<name>.bin` with owner-only permissions. Writes go through a
//! UUID-named temporary file in the same directory so a reader never sees a partial secret:
//! `set` replaces the file with a rename, `create` publishes it with a hard link, which
//! fails when the name already exists. Names come from outside the server, so one with a
//! path separator or NUL is refused.

use std::collections::HashMap;
use std::fs;
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

/// `SecretStoreError` union in `apps/server/src/auth/ServerSecretStore.ts`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretStoreError {
    Secure {
        resource: String,
        cause: String,
    },
    Name {
        resource: String,
    },
    Read {
        resource: String,
        cause: String,
    },
    TemporaryPath {
        resource: String,
        cause: String,
    },
    Persist {
        resource: String,
        cause: String,
        already_exists: bool,
    },
    RandomGeneration {
        resource: String,
        cause: String,
    },
    ConcurrentRead {
        resource: String,
    },
    Remove {
        resource: String,
        cause: String,
    },
    Decode {
        resource: String,
        cause: String,
    },
    Encode {
        resource: String,
        cause: String,
    },
}

impl SecretStoreError {
    /// The schema tag Node serializes the error with.
    pub fn tag(&self) -> &'static str {
        match self {
            Self::Secure { .. } => "SecretStoreSecureError",
            Self::Name { .. } => "SecretStoreNameError",
            Self::Read { .. } => "SecretStoreReadError",
            Self::TemporaryPath { .. } => "SecretStoreTemporaryPathError",
            Self::Persist { .. } => "SecretStorePersistError",
            Self::RandomGeneration { .. } => "SecretStoreRandomGenerationError",
            Self::ConcurrentRead { .. } => "SecretStoreConcurrentReadError",
            Self::Remove { .. } => "SecretStoreRemoveError",
            Self::Decode { .. } => "SecretStoreDecodeError",
            Self::Encode { .. } => "SecretStoreEncodeError",
        }
    }

    pub fn resource(&self) -> &str {
        match self {
            Self::Secure { resource, .. }
            | Self::Name { resource }
            | Self::Read { resource, .. }
            | Self::TemporaryPath { resource, .. }
            | Self::Persist { resource, .. }
            | Self::RandomGeneration { resource, .. }
            | Self::ConcurrentRead { resource }
            | Self::Remove { resource, .. }
            | Self::Decode { resource, .. }
            | Self::Encode { resource, .. } => resource,
        }
    }

    /// The underlying platform error text, when the variant carries a cause.
    pub fn cause(&self) -> Option<&str> {
        match self {
            Self::Secure { cause, .. }
            | Self::Read { cause, .. }
            | Self::TemporaryPath { cause, .. }
            | Self::Persist { cause, .. }
            | Self::RandomGeneration { cause, .. }
            | Self::Remove { cause, .. }
            | Self::Decode { cause, .. }
            | Self::Encode { cause, .. } => Some(cause),
            Self::Name { .. } | Self::ConcurrentRead { .. } => None,
        }
    }

    /// Node's `message` getter.
    pub fn message(&self) -> String {
        let resource = self.resource();
        match self {
            Self::Secure { .. } => format!("Failed to secure {resource}."),
            Self::Name { .. } => {
                format!("Refused {resource}: a secret name cannot contain a path separator.")
            }
            Self::Read { .. } => format!("Failed to read {resource}."),
            Self::TemporaryPath { .. } => {
                format!("Failed to create temporary path for {resource}.")
            }
            Self::Persist { .. } => format!("Failed to persist {resource}."),
            Self::RandomGeneration { .. } => {
                format!("Failed to generate random bytes for {resource}.")
            }
            Self::ConcurrentRead { .. } => {
                format!("Failed to read {resource} after concurrent creation.")
            }
            Self::Remove { .. } => format!("Failed to remove {resource}."),
            Self::Decode { .. } => format!("Failed to decode {resource}."),
            Self::Encode { .. } => format!("Failed to encode {resource}."),
        }
    }

    /// `isSecretAlreadyExistsError`: `create` found the name taken.
    pub fn is_secret_already_exists(&self) -> bool {
        matches!(
            self,
            Self::Persist {
                already_exists: true,
                ..
            }
        )
    }
}

impl std::fmt::Display for SecretStoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for SecretStoreError {}

/// Effect's `chmod` on Unix; on other platforms Node's `fs.chmod` only clears the read-only bit,
/// and every mode this store sets has the owner write bit.
pub(crate) fn chmod(path: &Path, _mode: u32) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(_mode))
    }
    #[cfg(not(unix))]
    {
        let mut permissions = fs::metadata(path)?.permissions();
        // Windows only: clear the read-only flag, which chmod with a write bit does there.
        #[allow(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(false);
        fs::set_permissions(path, permissions)
    }
}

fn append_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut value = path.as_os_str().to_os_string();
    value.push(suffix);
    PathBuf::from(value)
}

fn join_secret_name(name: &str) -> String {
    // Matches JavaScript's `JSON.stringify(name)` for quoting in messages.
    serde_json::to_string(name).unwrap_or_else(|_| format!("\"{name}\""))
}

/// `ServerSecretStore` service: the secrets directory and its operations.
pub struct ServerSecretStore {
    directory: PathBuf,
    /// Set when the secrets live here and never reach the disk.
    memory: Option<Mutex<HashMap<String, Vec<u8>>>>,
    empty_secret_repair: Mutex<()>,
}

impl ServerSecretStore {
    /// `make`: create the secrets directory and restrict it to the owner.
    pub fn open(directory: impl Into<PathBuf>) -> Result<Self, SecretStoreError> {
        let directory = directory.into();
        let resource = format!("secrets directory {}", directory.display());
        fs::create_dir_all(&directory).map_err(|error| SecretStoreError::Secure {
            resource: resource.clone(),
            cause: error.to_string(),
        })?;
        chmod(&directory, 0o700).map_err(|error| SecretStoreError::Secure {
            resource,
            cause: error.to_string(),
        })?;
        Ok(Self {
            directory,
            memory: None,
            empty_secret_repair: Mutex::new(()),
        })
    }

    /// `ServerSecretStore.of` over a `Map`, as `CodexChatGptHandoff.ts` makes. Its directory is
    /// empty: no other process can reach these secrets.
    pub fn in_memory() -> Self {
        Self {
            directory: PathBuf::new(),
            memory: Some(Mutex::default()),
            empty_secret_repair: Mutex::new(()),
        }
    }

    fn memory(&self) -> Option<MutexGuard<'_, HashMap<String, Vec<u8>>>> {
        let memory = self.memory.as_ref()?;
        Some(memory.lock().unwrap_or_else(PoisonError::into_inner))
    }

    pub fn directory(&self) -> &Path {
        &self.directory
    }

    fn resolve_secret_path(&self, name: &str) -> Result<PathBuf, SecretStoreError> {
        // Some names carry text from outside the server; one with a separator would leave the
        // directory.
        if name.contains(['/', '\\', '\0']) {
            return Err(SecretStoreError::Name {
                resource: format!("secret {}", join_secret_name(name)),
            });
        }
        Ok(self.directory.join(format!("{name}.bin")))
    }

    pub fn get(&self, name: &str) -> Result<Option<Vec<u8>>, SecretStoreError> {
        let secret_path = self.resolve_secret_path(name)?;
        if let Some(memory) = self.memory() {
            return Ok(memory.get(name).cloned());
        }
        match fs::read(&secret_path) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
            Err(error) => Err(SecretStoreError::Read {
                resource: format!("secret {name}"),
                cause: error.to_string(),
            }),
        }
    }

    pub fn set(&self, name: &str, value: &[u8]) -> Result<(), SecretStoreError> {
        let secret_path = self.resolve_secret_path(name)?;
        if let Some(mut memory) = self.memory() {
            memory.insert(name.to_owned(), value.to_owned());
            return Ok(());
        }
        self.set_at(name, &secret_path, value)
    }

    fn set_at(&self, name: &str, secret_path: &Path, value: &[u8]) -> Result<(), SecretStoreError> {
        let temp_path = append_suffix(secret_path, &format!(".{}.tmp", uuid::Uuid::new_v4()));
        let result = fs::write(&temp_path, value)
            .and_then(|()| chmod(&temp_path, 0o600))
            .and_then(|()| replace(&temp_path, secret_path))
            .and_then(|()| chmod(secret_path, 0o600));
        if let Err(error) = result {
            let _ = fs::remove_file(&temp_path);
            return Err(SecretStoreError::Persist {
                resource: format!("secret {name}"),
                cause: error.to_string(),
                already_exists: error.kind() == ErrorKind::AlreadyExists,
            });
        }
        Ok(())
    }

    /// `create`: publish a secret only if the name does not exist yet. A concurrent reader
    /// never observes a partially written secret because the temp file is fully written and
    /// synced before the link.
    pub fn create(&self, name: &str, value: &[u8]) -> Result<(), SecretStoreError> {
        let secret_path = self.resolve_secret_path(name)?;
        if let Some(mut memory) = self.memory() {
            if memory.contains_key(name) {
                return Err(SecretStoreError::Persist {
                    resource: format!("secret {name}"),
                    cause: "the secret exists".to_owned(),
                    already_exists: true,
                });
            }
            memory.insert(name.to_owned(), value.to_owned());
            return Ok(());
        }
        self.create_at(name, &secret_path, value)
    }

    fn create_at(
        &self,
        name: &str,
        secret_path: &Path,
        value: &[u8],
    ) -> Result<(), SecretStoreError> {
        let temp_path = append_suffix(secret_path, &format!(".{}.tmp", uuid::Uuid::new_v4()));
        let result = (|| -> io::Result<()> {
            let mut options = fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut file = options.open(&temp_path)?;
            file.write_all(value)?;
            file.sync_all()?;
            drop(file);
            chmod(&temp_path, 0o600)?;
            fs::hard_link(&temp_path, secret_path)?;
            Ok(())
        })();
        // `Effect.ensuring(fileSystem.remove(tempPath).pipe(Effect.ignore))`.
        let _ = fs::remove_file(&temp_path);
        result.map_err(|error| SecretStoreError::Persist {
            resource: format!("secret {name}"),
            cause: error.to_string(),
            already_exists: error.kind() == ErrorKind::AlreadyExists,
        })
    }

    pub fn get_or_create_random(
        &self,
        name: &str,
        bytes: usize,
    ) -> Result<Vec<u8>, SecretStoreError> {
        let mut existing = self.get(name)?;
        // Older builds could persist a 0-byte secret, which is never a usable key. Re-read under
        // the lock, and keep it until an interrupted removal settles, so a caller that saw the
        // empty file cannot remove a key another caller created.
        if matches!(&existing, Some(value) if value.is_empty()) {
            let _permit = match self.empty_secret_repair.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            existing = self.get(name)?;
            if matches!(&existing, Some(value) if value.is_empty()) {
                self.remove(name)?;
                existing = None;
            }
        }
        if let Some(value) = existing {
            return Ok(value);
        }
        let mut generated = vec![0u8; bytes];
        getrandom::fill(&mut generated).map_err(|error| SecretStoreError::RandomGeneration {
            resource: format!("secret {name}"),
            cause: error.to_string(),
        })?;
        match self.create(name, &generated) {
            Ok(()) => Ok(generated),
            Err(error) if error.is_secret_already_exists() => match self.get(name)? {
                Some(value) => Ok(value),
                None => Err(SecretStoreError::ConcurrentRead {
                    resource: format!("secret {name}"),
                }),
            },
            Err(error) => Err(error),
        }
    }

    pub fn remove(&self, name: &str) -> Result<(), SecretStoreError> {
        let secret_path = self.resolve_secret_path(name)?;
        if let Some(mut memory) = self.memory() {
            memory.remove(name);
            return Ok(());
        }
        match fs::remove_file(&secret_path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(error) => Err(SecretStoreError::Remove {
                resource: format!("secret {name}"),
                cause: error.to_string(),
            }),
        }
    }
}

#[cfg(not(windows))]
fn replace(from: &Path, to: &Path) -> io::Result<()> {
    fs::rename(from, to)
}

/// Windows does not replace a file that another process, such as a virus scanner, holds open. The
/// new value can be a renewed token that exists nowhere else.
#[cfg(windows)]
fn replace(from: &Path, to: &Path) -> io::Result<()> {
    const ERROR_ACCESS_DENIED: i32 = 5;
    const ERROR_SHARING_VIOLATION: i32 = 32;
    let is_held_open = |error: &io::Error| {
        matches!(
            error.raw_os_error(),
            Some(ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION)
        )
    };
    let mut renamed = fs::rename(from, to);
    for _ in 0..40 {
        if !renamed.as_ref().is_err_and(is_held_open) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
        renamed = fs::rename(from, to);
    }
    renamed
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[cfg(windows)]
    #[test]
    fn waits_for_whoever_holds_the_secret_it_replaces() {
        use std::os::windows::fs::OpenOptionsExt as _;
        const FILE_SHARE_READ: u32 = 1;
        let (_root, store) = store();
        store.set("rotating-token", b"old").expect("set");
        let path = store.directory().join("rotating-token.bin");
        let mut options = fs::OpenOptions::new();
        let reader = options.read(true).share_mode(FILE_SHARE_READ).open(path);
        let reader = reader.expect("reader");
        let reading = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(200));
            drop(reader);
        });
        store.set("rotating-token", b"new").expect("set");
        reading.join().expect("reader");
        let saved = store.get("rotating-token").expect("get");
        assert_eq!(saved.as_deref(), Some(b"new".as_slice()));
    }

    fn store() -> (tempfile::TempDir, ServerSecretStore) {
        let root = tempfile::tempdir().expect("temp dir");
        let secrets_dir = root.path().join("secrets");
        let store = ServerSecretStore::open(&secrets_dir).expect("open store");
        (root, store)
    }

    fn temp_entries(store: &ServerSecretStore) -> Vec<String> {
        fs::read_dir(store.directory())
            .expect("read secrets dir")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .filter(|name| name.ends_with(".tmp"))
            .collect()
    }

    #[test]
    fn open_creates_the_directory_and_restricts_it_to_the_owner() {
        let root = tempfile::tempdir().expect("temp dir");
        let secrets_dir = root.path().join("nested").join("secrets");
        let store = ServerSecretStore::open(&secrets_dir).expect("open store");
        assert_eq!(store.directory(), secrets_dir);
        assert!(secrets_dir.is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&secrets_dir)
                .expect("metadata")
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o700);
        }
    }

    #[test]
    fn get_returns_none_for_a_missing_secret_and_set_reads_back_written_bytes() {
        let (_root, store) = store();
        assert_eq!(store.get("signing-key").expect("get missing"), None);
        store.set("signing-key", b"first").expect("set");
        assert_eq!(
            store.get("signing-key").expect("get"),
            Some(b"first".to_vec())
        );
        store.set("signing-key", b"second").expect("overwrite");
        assert_eq!(
            store.get("signing-key").expect("get"),
            Some(b"second".to_vec())
        );
        assert!(temp_entries(&store).is_empty());
    }

    #[test]
    fn an_in_memory_store_answers_like_a_directory_and_names_none() {
        let store = ServerSecretStore::in_memory();
        assert_eq!(store.directory(), Path::new(""));
        assert_eq!(store.get("token").expect("get missing"), None);
        store.create("token", b"first").expect("create");
        let taken = store.create("token", b"second").expect_err("taken");
        assert!(taken.is_secret_already_exists());
        store.set("token", b"third").expect("set");
        assert_eq!(store.get("token").expect("get"), Some(b"third".to_vec()));
        assert!(!Path::new("token.bin").exists());
        store.remove("token").expect("remove");
        store.remove("token").expect("remove again");
        assert_eq!(store.get("token").expect("get removed"), None);
        store.set("../token", b"value").expect_err("a separator");
    }

    #[cfg(unix)]
    #[test]
    fn set_writes_the_secret_with_owner_only_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let (_root, store) = store();
        store.set("signing-key", b"secret").expect("set");
        let path = store.directory().join("signing-key.bin");
        let mode = fs::metadata(&path).expect("metadata").permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn names_with_a_path_separator_or_nul_are_refused() {
        let (_root, store) = store();
        for name in ["../escape", "a/b", "a\\b", "a\0b"] {
            let expected = format!("secret {}", serde_json::to_string(name).expect("json"));
            for result in [
                store.get(name).map(|_| ()),
                store.set(name, b"x"),
                store.create(name, b"x"),
                store.get_or_create_random(name, 4).map(|_| ()),
                store.remove(name),
            ] {
                let error = result.expect_err("refused");
                assert_eq!(error.tag(), "SecretStoreNameError");
                assert_eq!(error.resource(), expected);
                assert_eq!(
                    error.message(),
                    format!("Refused {expected}: a secret name cannot contain a path separator.")
                );
            }
        }
        assert!(temp_entries(&store).is_empty());
    }

    #[test]
    fn create_publishes_a_new_secret_and_refuses_an_existing_name() {
        let (_root, store) = store();
        store.create("key", b"one").expect("create");
        assert_eq!(store.get("key").expect("get"), Some(b"one".to_vec()));
        let error = store.create("key", b"two").expect_err("already exists");
        assert_eq!(error.tag(), "SecretStorePersistError");
        assert!(error.is_secret_already_exists());
        assert_eq!(error.message(), "Failed to persist secret key.");
        assert_eq!(store.get("key").expect("get"), Some(b"one".to_vec()));
        assert!(temp_entries(&store).is_empty());
    }

    #[test]
    fn remove_deletes_a_secret_and_ignores_a_missing_one() {
        let (_root, store) = store();
        store.remove("absent").expect("missing is fine");
        store.create("key", b"value").expect("create");
        store.remove("key").expect("remove");
        assert_eq!(store.get("key").expect("get"), None);
        store.remove("key").expect("removed twice is fine");
    }

    #[test]
    fn get_or_create_random_generates_once_and_reuses_the_stored_secret() {
        let (_root, store) = store();
        let first = store
            .get_or_create_random("signing-key", 32)
            .expect("first");
        assert_eq!(first.len(), 32);
        assert!(first.iter().any(|byte| *byte != 0));
        let second = store
            .get_or_create_random("signing-key", 32)
            .expect("second");
        assert_eq!(first, second);
        assert_eq!(store.get("signing-key").expect("get"), Some(first));
    }

    #[test]
    fn get_or_create_random_keeps_a_non_empty_secret_whatever_its_length() {
        let (_root, store) = store();
        store.set("tiny", b"x").expect("set");
        assert_eq!(
            store.get_or_create_random("tiny", 32).expect("kept"),
            b"x".to_vec()
        );
    }

    #[test]
    fn get_or_create_random_repairs_a_zero_byte_secret() {
        let (_root, store) = store();
        store.set("signing-key", b"").expect("empty secret");
        let value = store
            .get_or_create_random("signing-key", 16)
            .expect("repaired");
        assert_eq!(value.len(), 16);
        assert!(!value.is_empty());
        assert_eq!(store.get("signing-key").expect("get"), Some(value.clone()));
        assert_eq!(
            store
                .get_or_create_random("signing-key", 16)
                .expect("stable"),
            value
        );
        assert!(temp_entries(&store).is_empty());
    }

    #[test]
    fn get_or_create_random_can_request_zero_bytes() {
        let (_root, store) = store();
        assert_eq!(
            store.get_or_create_random("empty", 0).expect("zero"),
            Vec::<u8>::new()
        );
    }

    #[test]
    fn read_errors_are_reported_as_secret_store_read_errors() {
        let (_root, store) = store();
        // A folder at the secret's path cannot be read as bytes.
        fs::create_dir(store.directory().join("blocked.bin")).expect("dir");
        let error = store.get("blocked").expect_err("read fails");
        assert_eq!(error.tag(), "SecretStoreReadError");
        assert_eq!(error.resource(), "secret blocked");
        assert!(error.cause().is_some());
        assert_eq!(error.message(), "Failed to read secret blocked.");
    }
}

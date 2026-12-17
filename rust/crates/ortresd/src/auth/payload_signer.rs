#![allow(dead_code)]

//! HMAC-SHA256 signatures over UTF-8 payloads, ported from
//! `apps/server/src/auth/PayloadSigner.ts`.

use std::convert::Infallible;
use std::sync::Mutex;

use sha2::{Digest, Sha256};

const HMAC_BLOCK_SIZE: usize = 64;

type SecretLoader<E> = Box<dyn Fn(&str, usize) -> Result<Vec<u8>, E> + Send + Sync>;

/// HMAC-SHA256 signatures over UTF-8 payloads, as unpadded base64url.
pub struct PayloadSigner<E = Infallible> {
    key: KeySource<E>,
}

enum KeySource<E> {
    Loaded(Vec<u8>),
    Lazy(Mutex<LazyKey<E>>),
}

struct LazyKey<E> {
    secret_name: String,
    get_or_create_random: SecretLoader<E>,
    key: Option<Vec<u8>>,
}

fn utf8(value: &str) -> &[u8] {
    value.as_bytes()
}

fn from_key<E>(key: KeySource<E>) -> PayloadSigner<E> {
    PayloadSigner { key }
}

impl<E> PayloadSigner<E> {
    fn load_key(&self) -> Result<Vec<u8>, E> {
        match &self.key {
            KeySource::Loaded(key) => Ok(key.clone()),
            KeySource::Lazy(state) => {
                let mut guard = match state.lock() {
                    Ok(guard) => guard,
                    Err(poisoned) => poisoned.into_inner(),
                };
                if let Some(key) = &guard.key {
                    return Ok(key.clone());
                }
                let bytes = (guard.get_or_create_random)(&guard.secret_name, 32)?;
                guard.key = Some(bytes.clone());
                Ok(bytes)
            }
        }
    }

    pub fn sign(&self, payload: &str) -> Result<String, E> {
        let key = self.load_key()?;
        let tag = hmac_sha256(&key, utf8(payload));
        Ok(base64url_encode(&tag))
    }

    pub fn verify(&self, payload: &str, signature: &str) -> Result<bool, E> {
        let Some(tag) = base64url_decode(signature) else {
            return Ok(false);
        };
        let key = self.load_key()?;
        let expected = hmac_sha256(&key, utf8(payload));
        Ok(timing_safe_equal(&expected, &tag))
    }
}

/// A signer for secret bytes the caller already holds.
pub fn from_secret(secret: &[u8]) -> Option<PayloadSigner<Infallible>> {
    if secret.is_empty() {
        return None;
    }
    Some(from_key(KeySource::Loaded(secret.to_vec())))
}

/// A signer keyed by a named server secret. The secret store is not ported yet (`ServerSecretStore`,
/// #1134), so the loader is injected explicitly and only called on first use, so store failures
/// reach callers.
pub fn make<E>(
    secret_name: &str,
    get_or_create_random: impl Fn(&str, usize) -> Result<Vec<u8>, E> + Send + Sync + 'static,
) -> PayloadSigner<E> {
    from_key(KeySource::Lazy(Mutex::new(LazyKey {
        secret_name: secret_name.to_owned(),
        get_or_create_random: Box::new(get_or_create_random),
        key: None,
    })))
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut key_block = [0u8; HMAC_BLOCK_SIZE];
    if key.len() > HMAC_BLOCK_SIZE {
        let digest = Sha256::digest(key);
        key_block[..32].copy_from_slice(&digest);
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }
    let mut inner = Sha256::new();
    for byte in &key_block {
        inner.update([byte ^ 0x36]);
    }
    inner.update(data);
    let inner_hash = inner.finalize();
    let mut outer = Sha256::new();
    for byte in &key_block {
        outer.update([byte ^ 0x5c]);
    }
    outer.update(inner_hash);
    let digest = outer.finalize();
    let mut tag = [0u8; 32];
    tag.copy_from_slice(&digest);
    tag
}

fn timing_safe_equal(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    // `black_box` keeps the optimizer from turning this into an early-exit or short comparison.
    let mut difference = 0u8;
    for (a, b) in left.iter().zip(right) {
        let byte_difference = std::hint::black_box(a ^ b);
        difference = std::hint::black_box(difference | byte_difference);
    }
    std::hint::black_box(difference) == 0
}

fn base64url_char(index: u8) -> char {
    match index {
        0..=25 => char::from(b'A' + index),
        26..=51 => char::from(b'a' + index - 26),
        52..=61 => char::from(b'0' + index - 52),
        62 => '-',
        _ => '_',
    }
}

fn base64url_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let Some(&first) = chunk.first() else {
            continue;
        };
        out.push(base64url_char((first >> 2) & 0x3f));
        let second = chunk.get(1).copied().unwrap_or(0);
        out.push(base64url_char(((first & 0x03) << 4) | (second >> 4)));
        if let Some(&third) = chunk.get(2) {
            out.push(base64url_char(((second & 0x0f) << 2) | (third >> 6)));
            out.push(base64url_char(third & 0x3f));
        } else if chunk.len() == 2 {
            out.push(base64url_char((second & 0x0f) << 2));
        }
    }
    out
}

fn base64url_decode(input: &str) -> Option<Vec<u8>> {
    let stripped: String = if input.contains(['\n', '\r']) {
        input
            .chars()
            .filter(|character| *character != '\n' && *character != '\r')
            .collect()
    } else {
        input.to_owned()
    };
    let bytes = stripped.as_bytes();
    let length = bytes.len();
    let padded = stripped.ends_with('=');
    if (padded && !length.is_multiple_of(4)) || (!padded && length % 4 == 1) {
        return None;
    }
    if !valid_base64url(bytes) {
        return None;
    }
    let end = if !padded {
        length
    } else if bytes.get(length.saturating_sub(2)) == Some(&b'=') {
        length - 2
    } else {
        length - 1
    };
    let mut result = Vec::with_capacity(end * 3 / 4);
    let full_end = end & !3;
    let mut index = 0;
    while index < full_end {
        let a = base64url_code(*bytes.get(index)?)?;
        let b = base64url_code(*bytes.get(index + 1)?)?;
        let c = base64url_code(*bytes.get(index + 2)?)?;
        let d = base64url_code(*bytes.get(index + 3)?)?;
        result.push((a << 2) | (b >> 4));
        result.push((b << 4) | (c >> 2));
        result.push((c << 6) | d);
        index += 4;
    }
    if end > full_end {
        let a = base64url_code(*bytes.get(full_end)?)?;
        let b = base64url_code(*bytes.get(full_end + 1)?)?;
        result.push((a << 2) | (b >> 4));
        if end - full_end == 3 {
            let c = base64url_code(*bytes.get(full_end + 2)?)?;
            result.push((b << 4) | (c >> 2));
        }
    }
    Some(result)
}

fn valid_base64url(bytes: &[u8]) -> bool {
    let mut padding = 0usize;
    let mut saw_padding = false;
    for &byte in bytes {
        if byte == b'=' {
            saw_padding = true;
            padding += 1;
            if padding > 2 {
                return false;
            }
        } else if saw_padding || !(byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_') {
            return false;
        }
    }
    true
}

fn base64url_code(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'-' => Some(62),
        b'_' => Some(63),
        _ => None,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    struct StoreError;

    #[test]
    fn from_secret_rejects_an_empty_key() {
        assert!(from_secret(&[]).is_none());
        assert!(from_secret(b"secret").is_some());
    }

    #[test]
    fn sign_matches_hmac_sha256_base64url() {
        let signer = from_secret(b"secret").expect("signer");
        assert_eq!(
            signer.sign("hello").unwrap(),
            "iKqz7ejTrflNJquQ07r9SiCDBww7zOnAFO4EpEOEfAs"
        );
        assert_eq!(
            signer.sign("café").unwrap(),
            "s1z38Q2lPM7SJpa7T1RpkMYY-LZ2WuhLZ3V0ZPBM4tw"
        );
        assert_eq!(
            base64url_encode(&hmac_sha256(b"secret", utf8("hello"))),
            "iKqz7ejTrflNJquQ07r9SiCDBww7zOnAFO4EpEOEfAs"
        );
    }

    #[test]
    fn hashes_secrets_longer_than_the_block_size() {
        let signer = from_secret(&vec![b'k'; 100]).expect("signer");
        assert_eq!(
            signer.sign("long key").unwrap(),
            "WQPu3v4Luj8VtlhxXkHXHxhIc5vd8Z5JfpaN9XI9zVY"
        );
    }

    #[test]
    fn verifies_valid_and_rejects_invalid_signatures() {
        let signer = from_secret(b"secret").expect("signer");
        let signature = signer.sign("hello").unwrap();
        assert_eq!(signature.len(), 43);
        assert!(signer.verify("hello", &signature).unwrap());
        assert!(signer.verify("hello", &format!("{signature}=")).unwrap());
        assert!(signer.verify("hello", &format!("{signature}\n")).unwrap());
        assert!(!signer.verify("hello", "not base64!").unwrap());
        assert!(!signer.verify("hello", "abcde").unwrap());
        assert!(!signer.verify("hello", "AAAA").unwrap());
        assert!(!signer.verify("hello!", &signature).unwrap());
        assert!(
            !signer
                .verify("hello", "jKqz7ejTrflNJquQ07r9SiCDBww7zOnAFO4EpEOEfAs")
                .unwrap()
        );
        assert!(base64url_decode("iKqz7ejTrflNJquQ07r9SiCDBww7zOnAFO4EpEOEfAs").is_some());
        assert!(base64url_decode("====").is_none());
        assert!(base64url_decode("iKqz7ejTrflNJquQ07r9SiCDBww7zOnAFO4EpEOEfAs===").is_none());
    }

    #[test]
    fn make_calls_get_or_create_random_once_and_caches_the_key() {
        let calls = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let counter = Arc::clone(&calls);
        let recorded = Arc::clone(&requests);
        let signer = make("server-signing-key", move |name: &str, bytes: usize| {
            counter.fetch_add(1, Ordering::SeqCst);
            recorded.lock().unwrap().push((name.to_owned(), bytes));
            Ok::<Vec<u8>, StoreError>(vec![7u8; bytes])
        });
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        let signature = signer.sign("payload").unwrap();
        assert_eq!(signature, "Ptsv8pmbZgoaLIZZ1ldFr7JNe7WSSFUYh0D8_9bejxs");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(signer.verify("payload", &signature).unwrap());
        assert_eq!(signer.sign("payload").unwrap(), signature);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            *requests.lock().unwrap(),
            vec![("server-signing-key".to_owned(), 32)]
        );
    }

    #[test]
    fn make_does_not_load_the_key_for_an_invalid_signature() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        let signer: PayloadSigner<StoreError> =
            make("server-signing-key", move |_name: &str, bytes: usize| {
                counter.fetch_add(1, Ordering::SeqCst);
                Ok(vec![7u8; bytes])
            });
        assert_eq!(signer.verify("payload", "not base64!"), Ok(false));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(signer.verify("payload", "AAAA"), Ok(false));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn make_propagates_store_failures_and_retries_on_the_next_call() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        let signer = make("server-signing-key", move |_name: &str, bytes: usize| {
            if counter.fetch_add(1, Ordering::SeqCst) == 0 {
                Err(StoreError)
            } else {
                Ok(vec![7u8; bytes])
            }
        });
        assert_eq!(signer.sign("payload"), Err(StoreError));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let signature = signer.sign("payload").unwrap();
        assert_eq!(signature, "Ptsv8pmbZgoaLIZZ1ldFr7JNe7WSSFUYh0D8_9bejxs");
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert!(signer.verify("payload", &signature).unwrap());
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn timing_safe_equal_accepts_valid_and_rejects_invalid_signatures() {
        let signer = from_secret(b"secret").expect("signer");
        let signature = signer.sign("payload").unwrap();
        assert!(signer.verify("payload", &signature).unwrap());

        let expected = hmac_sha256(b"secret", utf8("payload"));
        let mut altered = expected;
        altered[0] ^= 1;
        let altered_signature = base64url_encode(&altered);
        assert_ne!(altered_signature, signature);
        assert!(!signer.verify("payload", &altered_signature).unwrap());

        assert!(timing_safe_equal(&expected, &expected));
        assert!(!timing_safe_equal(&expected, &altered));
        assert!(!timing_safe_equal(&expected, &expected[..31]));
    }
}

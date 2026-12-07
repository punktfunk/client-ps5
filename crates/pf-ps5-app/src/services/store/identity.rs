//! The client's two certificate/key pairs, kept as PEMs next to the document: P-256, which hosts
//! name this device by, and ML-DSA-87, which a host pins once it answered this device's offer.
//!
//! Outside `settings.json` on purpose: a document that fails to parse can fall back to defaults
//! without silently discarding the identity every host has pinned.
use std::path::Path;
use std::sync::{Mutex, OnceLock, PoisonError};

use anyhow::{Context, Result};
use punktfunk_core::quic::endpoint;

/// Loads the P-256 identity, generating and writing one on first run, or when the pair on disk
/// cannot be used at all. A file that exists but can't be read is an error, and the pair
/// stays: a new one would need pairing again on every host.
pub fn load_or_create_identity() -> Result<(String, String)> {
    identity_in(&super::app_dir(), P256)
}

static PQ: OnceLock<(String, String)> = OnceLock::new();

/// The ML-DSA-87 identity, made once beside [`load_or_create_identity`]'s and kept the same way.
/// Read once a process: a success is cached, a failure is tried again on the next call.
pub fn load_or_create_pq_identity() -> Result<&'static (String, String)> {
    if let Some(pq) = PQ.get() {
        return Ok(pq);
    }
    let pq = identity_in(&super::app_dir(), MLDSA87)?;
    Ok(PQ.get_or_init(|| pq))
}

/// [`load_or_create_pq_identity`], a failure logged and read as none: the caller stays on P-256.
pub fn pq_identity() -> Option<&'static (String, String)> {
    load_or_create_pq_identity()
        .inspect_err(|e| tracing::warn!(error = %format!("{e:#}"), "ML-DSA-87 identity unavailable"))
        .ok()
}

/// The ML-DSA-87 identity if this process already holds it. Never reads or makes the files, so a
/// menu-thread caller doesn't stall after a failed load.
pub fn pq_identity_loaded() -> Option<&'static (String, String)> {
    PQ.get()
}

/// An identity's certificate file, key file, and how a missing pair is made.
type Pair = (
    &'static str,
    &'static str,
    fn() -> endpoint::anyhow_result::Result<(String, String)>,
);
const P256: Pair = ("client-cert.pem", "client-key.pem", endpoint::generate_identity);
const MLDSA87: Pair = (
    "client-mldsa87-cert.pem",
    "client-mldsa87-key.pem",
    endpoint::generate_identity_mldsa87,
);

/// The pair in `dir`, made when it is missing or unusable. One caller at a time, so a menu
/// worker and the main thread never both write a pair and keep different halves.
fn identity_in(dir: &Path, (cert_file, key_file, generate): Pair) -> Result<(String, String)> {
    static MAKING: Mutex<()> = Mutex::new(());
    let _one = MAKING.lock().unwrap_or_else(PoisonError::into_inner);
    let (cert_path, key_path) = (dir.join(cert_file), dir.join(key_file));
    if let (Some(cert), Some(key)) = (read_pem(&cert_path)?, read_pem(&key_path)?) {
        if usable(&cert, &key) {
            return Ok((cert, key));
        }
        // A first-run write torn by a power cut, say: it could never have connected.
        tracing::warn!(file = cert_file, "unusable client identity replaced");
    }
    let (cert, key) = generate().context("generate identity")?;
    // Write-then-rename, as the document is: a cut mid-write must not leave a half PEM.
    crate::services::atomic::write(&cert_path, &cert, cert_file)?;
    crate::services::atomic::write(&key_path, &key, key_file)?;
    Ok((cert, key))
}

/// A PEM file's text, or `None` when it is missing or not text: a pair that can't connect.
fn read_pem(path: &Path) -> Result<Option<String>> {
    use std::io::ErrorKind::{InvalidData, NotFound};
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if matches!(e.kind(), NotFound | InvalidData) => Ok(None),
        Err(e) => Err(e).with_context(|| format!("read {}", path.display())),
    }
}

/// Whether the pair parses the way every consumer (the mTLS agent, the QUIC endpoint) reads it,
/// and the key belongs to the certificate (`CertifiedKey::keys_match`). A key whose match can't
/// be told counts as usable: replacing a pinned pair costs a pairing on every host. Nothing here
/// can tell a pair this host never pinned from one it did.
fn usable(cert: &str, key: &str) -> bool {
    use rustls::pki_types::pem::PemObject;
    use rustls::pki_types::{CertificateDer, PrivateKeyDer};
    let (Ok(cert), Ok(key)) = (
        CertificateDer::from_pem_slice(cert.as_bytes()),
        PrivateKeyDer::from_pem_slice(key.as_bytes()),
    ) else {
        return false;
    };
    rustls::sign::CertifiedKey::from_der(vec![cert], key, &punktfunk_core::tls::peer_provider()).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("pf-ps5-identity-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Each pair is made once and kept, in files of its own: making one leaves the other.
    #[test]
    fn each_pair_is_made_once_and_kept() {
        let dir = scratch("kept");
        let p256 = identity_in(&dir, P256).unwrap();
        let pq = identity_in(&dir, MLDSA87).unwrap();
        assert_ne!(p256, pq);
        assert_eq!(identity_in(&dir, P256).unwrap(), p256);
        assert_eq!(identity_in(&dir, MLDSA87).unwrap(), pq);
        assert!(dir.join("client-mldsa87-key.pem").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A torn key, or a key from another pair, is replaced by a whole new pair.
    #[test]
    fn a_torn_or_mismatched_pair_is_replaced() {
        for (name, pair) in [("p256", P256), ("mldsa87", MLDSA87)] {
            let dir = scratch(&format!("torn-{name}"));
            let first = identity_in(&dir, pair).unwrap();
            std::fs::write(dir.join(pair.1), "").unwrap();
            let second = identity_in(&dir, pair).unwrap();
            assert_ne!(second, first, "{name}: torn");
            assert_eq!(
                identity_in(&dir, pair).unwrap(),
                second,
                "{name}: the new pair is whole"
            );

            let (_, stranger) = (pair.2)().unwrap();
            std::fs::write(dir.join(pair.1), stranger).unwrap();
            let third = identity_in(&dir, pair).unwrap();
            assert_ne!(third.0, second.0, "{name}: mismatched");
            assert_eq!(identity_in(&dir, pair).unwrap(), third, "{name}: and it matches");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// A key that exists but can't be read is an error, and the cert beside it stays.
    #[test]
    fn an_unreadable_key_keeps_the_pair() {
        for (name, pair) in [("p256", P256), ("mldsa87", MLDSA87)] {
            let dir = scratch(&format!("unreadable-{name}"));
            std::fs::create_dir_all(dir.join(pair.1)).unwrap();
            std::fs::write(dir.join(pair.0), "cert").unwrap();
            assert!(identity_in(&dir, pair).is_err());
            assert_eq!(std::fs::read_to_string(dir.join(pair.0)).unwrap(), "cert");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}

//! Content-addressed blob storage.
//!
//! The digest *is* the address: a blob is stored under ``sha256(bytes)`` of its
//! own content, so identity never depends on location (C1). ``LocalBackend`` is
//! the filesystem implementation (two-char fanout, atomic writes).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, PermissionsExt};

use crate::identity::{is_digest, sha256_hex};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// A storage error: a non-digest address or a missing blob.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CasError {
    InvalidDigest,
    Missing,
    OutOfRange,
}

fn validate_digest(digest: &str) -> Result<(), CasError> {
    if is_digest(digest) {
        Ok(())
    } else {
        Err(CasError::InvalidDigest)
    }
}

/// Filesystem fanout backend: ``root/<digest[:2]>/<digest[2:]>``.
#[derive(Debug, Clone)]
pub struct LocalBackend {
    root: PathBuf,
}

impl LocalBackend {
    pub fn new(root: PathBuf) -> LocalBackend {
        LocalBackend { root }
    }

    fn path(&self, digest: &str) -> PathBuf {
        self.root.join(&digest[..2]).join(&digest[2..])
    }

    fn put(&self, digest: &str, data: &[u8]) -> Result<(), CasError> {
        let path = self.path(digest);
        if path.exists() {
            return Ok(());
        }
        std::fs::create_dir_all(path.parent().expect("fanout has a parent"))?;
        let tmp = path.with_file_name(format!(
            ".tmp-{}-{}",
            std::process::id(),
            TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::write(&tmp, data)?;
        if let Err(e) = std::fs::rename(&tmp, &path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e.into());
        }
        // Blob content can be sensitive; keep personal stores owner-only, but
        // preserve group rw and setgid when the CAS root is a setgid shared dir.
        #[cfg(unix)]
        {
            let shared = std::fs::metadata(&self.root)
                .map(|m| m.mode() & 0o2000 != 0)
                .unwrap_or(false);
            let (file_mode, dir_mode) = if shared {
                (0o660, 0o2770)
            } else {
                (0o600, 0o700)
            };
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(file_mode));
            let _ = std::fs::set_permissions(
                path.parent().expect("fanout has a parent"),
                std::fs::Permissions::from_mode(dir_mode),
            );
            let _ = std::fs::set_permissions(&self.root, std::fs::Permissions::from_mode(dir_mode));
        }
        Ok(())
    }

    fn get(&self, digest: &str) -> Result<Vec<u8>, CasError> {
        match std::fs::read(self.path(digest)) {
            Ok(bytes) => Ok(bytes),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(CasError::Missing),
            Err(e) => Err(e.into()),
        }
    }

    fn has(&self, digest: &str) -> bool {
        self.path(digest).is_file()
    }
}

/// Content-addressed blob store over the filesystem backend.
#[derive(Debug, Clone)]
pub struct Cas {
    backend: LocalBackend,
}

impl Cas {
    pub fn local(root: impl AsRef<Path>) -> Cas {
        Cas { backend: LocalBackend::new(root.as_ref().to_path_buf()) }
    }

    /// Store ``data`` under its own sha256; return the digest.
    pub fn put(&self, data: &[u8]) -> String {
        let digest = sha256_hex(data);
        self.backend.put(&digest, data).expect("cas write");
        digest
    }

    /// Whether a blob is stored under ``digest`` (rejects a non-digest string).
    pub fn has(&self, digest: &str) -> bool {
        validate_digest(digest).is_ok() && self.backend.has(digest)
    }

    /// Return blob bytes for ``digest``.
    pub fn get(&self, digest: &str) -> Result<Vec<u8>, CasError> {
        validate_digest(digest)?;
        self.backend.get(digest)
    }

    /// Whether the bytes stored under ``digest`` hash back to it.
    pub fn verify(&self, digest: &str) -> bool {
        match self.get(digest) {
            Ok(bytes) => sha256_hex(&bytes) == digest,
            Err(_) => false,
        }
    }

    /// The exact ``blob[offset .. offset + length]`` sub-slice, bounds-checked.
    pub fn read_span(&self, digest: &str, offset: usize, length: usize) -> Result<Vec<u8>, CasError> {
        let blob = self.get(digest)?;
        if offset > blob.len() || length > blob.len() - offset {
            return Err(CasError::OutOfRange);
        }
        Ok(blob[offset..offset + length].to_vec())
    }
}

impl From<std::io::Error> for CasError {
    fn from(e: std::io::Error) -> CasError {
        if e.kind() == std::io::ErrorKind::NotFound {
            CasError::Missing
        } else {
            CasError::InvalidDigest
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn put_get_verify() {
        let dir = std::env::temp_dir().join(format!("cas-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let cas = Cas::local(&dir);
        let digest = cas.put(b"hello world");
        assert_eq!(cas.get(&digest).unwrap(), b"hello world");
        assert!(cas.verify(&digest));
        assert!(cas.has(&digest));
        assert_eq!(cas.read_span(&digest, 0, 5).unwrap(), b"hello");
        assert_eq!(cas.read_span(&digest, 0, 11).unwrap(), b"hello world");
        assert!(matches!(cas.read_span(&digest, 0, 12), Err(CasError::OutOfRange)));
        assert!(matches!(cas.get("not-a-digest"), Err(CasError::InvalidDigest)));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

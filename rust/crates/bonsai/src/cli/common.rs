//! Shared CLI plumbing: store resolution, opening, writes, and labels.

use bonsai_substrate::identity::py_repr_str;
use std::path::{Path, PathBuf};

use bonsai_substrate::events::RejectReason;
use bonsai_substrate::log::AppendResult;
use bonsai_substrate::trunk::TrunkRegistry;
use serde_json::Value;

use crate::Contract;

pub const EXIT_OK: i32 = 0;
pub const EXIT_REFUSED: i32 = 1;
pub const EXIT_USAGE: i32 = 2;
pub const EXIT_INTERNAL: i32 = 70;

pub use crate::error::{short, CliError};

pub fn registry() -> Result<TrunkRegistry, CliError> {
    TrunkRegistry::load(None).map_err(|e| CliError(e.to_string()))
}

fn trunk_path(name: &str) -> Result<PathBuf, CliError> {
    let registry = registry()?;
    let canonical = registry.resolve_name(name);
    let path = registry.get(canonical).cloned().ok_or_else(|| {
        if canonical != name {
            CliError(format!(
                "no Trunk named {} (alias -> {}); run `climb` to list them",
                py_repr_str(name),
                py_repr_str(canonical)
            ))
        } else {
            CliError(format!(
                "no Trunk named {}; run `climb` to list them",
                py_repr_str(name)
            ))
        }
    })?;
    if !path.is_dir() {
        return Err(CliError(format!(
            "Trunk {} points at a missing directory: {}",
            py_repr_str(name),
            path.display()
        )));
    }
    Ok(path)
}

/// The store a command targets: ``--root`` > ``--trunk`` > env > registry > ~/.bonsai.
pub fn store_root(root: Option<&str>, trunk: Option<&str>) -> Result<PathBuf, CliError> {
    if root.is_some() && trunk.is_some() {
        return Err(CliError("give --root or --trunk, not both".into()));
    }
    if let Some(root) = root {
        return Ok(shellexpand(root));
    }
    if let Some(trunk) = trunk {
        return trunk_path(trunk);
    }
    if let Ok(env_root) = std::env::var("BONSAI_ROOT") {
        if !env_root.is_empty() {
            return Ok(shellexpand(&env_root));
        }
    }
    if let Ok(env_trunk) = std::env::var("BONSAI_TRUNK") {
        if !env_trunk.is_empty() {
            return trunk_path(&env_trunk);
        }
    }
    if let Some(current) = registry()?.current {
        return trunk_path(&current);
    }
    Ok(shellexpand("~/.bonsai"))
}

fn shellexpand(path: &str) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/") {
        home().join(rest)
    } else if path == "~" {
        home()
    } else {
        PathBuf::from(path)
    }
}

fn home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default()
}

/// Open the store at ``root`` (CAS + Log + the read/write contract).
pub fn open(root: &Path) -> Contract {
    Contract::open(root)
}

/// Open the store, optionally forcing shared (`02770`/`0660`) modes.
pub fn open_with_shared(root: &Path, shared: bool) -> Contract {
    if shared {
        Contract::open_shared(root)
    } else {
        Contract::open(root)
    }
}

pub fn read_bytes(path: &str) -> Result<Vec<u8>, CliError> {
    std::fs::read(path).map_err(|e| CliError(e.to_string()))
}

/// Python ``shlex.quote``: single-quote a shell word when it needs it.
pub fn shell_quote(s: &str) -> String {
    if s.is_empty() {
        return "''".to_string();
    }
    if s.chars()
        .all(|c| c.is_alphanumeric() || "@%+=:,./-".contains(c))
    {
        return s.to_string();
    }
    format!("'{}'", s.replace('\'', "'\"'\"'"))
}

/// Expand a leading ``~`` / ``~/`` (Python ``Path.expanduser``).
pub fn expanduser(s: &str) -> String {
    if s == "~" {
        return std::env::var_os("HOME")
            .map(|h| h.to_string_lossy().into_owned())
            .unwrap_or_default();
    }
    if let Some(rest) = s.strip_prefix("~/") {
        return std::env::var_os("HOME")
            .map(|h| Path::new(&h).join(rest).to_string_lossy().into_owned())
            .unwrap_or_else(|| s.to_string());
    }
    s.to_string()
}

/// Write restored bytes owner-only (0600), refusing a symlinked destination.
pub fn write_restored(destination: &str, data: &[u8]) -> Result<(), CliError> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    opts.custom_flags(libc::O_NOFOLLOW);
    opts.mode(0o600);
    let mut f = match opts.open(destination) {
        Ok(f) => f,
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => {
            return Err(CliError(format!(
                "refusing to write through a symlink: {destination}"
            )));
        }
        Err(e) => return Err(CliError(e.to_string())),
    };
    use std::io::Write;
    f.write_all(data).map_err(|e| CliError(e.to_string()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(destination, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

pub fn blob_size(contract: &Contract, digest: &str) -> Result<usize, CliError> {
    Ok(resolve_blob(contract, digest)?.len())
}

pub fn resolve_blob(contract: &Contract, digest: &str) -> Result<Vec<u8>, CliError> {
    contract
        .resolve(digest)
        .ok_or_else(|| CliError(format!("no blob {} in the CAS", short(digest, false))))
}

/// The declared author for a write (no default — the caller states it).
pub fn author(value: Option<&str>) -> Result<&str, CliError> {
    value.ok_or_else(|| {
        CliError("a write requires an explicit --author (human, agent, root, or system)".into())
    })
}

/// Print a gate refusal, and the next step when it recorded a proposal.
pub fn print_reject(
    reason: RejectReason,
    detail: Option<&str>,
    proposal: Option<&str>,
    root: Option<&Path>,
    context: &str,
) {
    let detail_text = detail.map(|d| format!(" ({d})")).unwrap_or_default();
    eprintln!("rejected: {}{detail_text}{context}", reason.as_str());
    if reason != RejectReason::ApprovalRequired {
        return;
    }
    let Some(proposal) = proposal else { return };
    eprintln!(
        "  proposal {} recorded",
        &proposal[..proposal.len().min(12)]
    );
    let root_prefix = root
        .map(|r| format!("--root {} ", shell_quote(&r.display().to_string())))
        .unwrap_or_default();
    eprintln!(
        "  approve: bonsai {root_prefix}--author human approve {}",
        &proposal[..proposal.len().min(12)]
    );
}

/// Relay a write; print the outcome and return the exit code.
pub fn write(contract: &mut Contract, event: &Value, author: &str, root: &Path) -> i32 {
    match contract.append(event, author) {
        AppendResult::Reject(r) => {
            print_reject(
                r.reason,
                r.detail.as_deref(),
                r.proposal.as_deref(),
                Some(root),
                "",
            );
            EXIT_REFUSED
        }
        AppendResult::Accept(a) => {
            println!("accepted: seq {}  {}", a.event.seq, &a.event.hash[..12]);
            EXIT_OK
        }
    }
}

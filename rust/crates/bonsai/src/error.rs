//! User-facing failure type and display helpers shared by the library and the
//! CLI. Living below `cli` lets library code (query/ops) return it without
//! depending on the command-line shell.

/// A user-facing failure (reported, no traceback).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliError(pub String);

impl std::fmt::Display for CliError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for CliError {}

/// Shorten an id for display (first 12 chars unless `full`).
pub fn short(value: &str, full: bool) -> String {
    if full {
        value.to_string()
    } else {
        value.chars().take(12).collect()
    }
}

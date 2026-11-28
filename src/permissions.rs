//! Approval rules and command splitting live in the shared core (`arce_base::permissions`);
//! they are re-exported here so the rest of the CLI keeps using `crate::permissions::…`.
//!
//! `resolve` keeps the two-argument form: it fills in the home directory itself.

pub use arce_base::permissions::{Decision, PermissionState, Rule, ToolKind, normalize, split_shell};

use std::path::Path;

use dirs::home_dir;

/// `resolve` with the home directory filled in from `dirs::home_dir()`.
pub fn resolve(cwd: &Path, path: &str) -> std::path::PathBuf {
    arce_base::permissions::resolve(cwd, home_dir().as_deref(), path)
}

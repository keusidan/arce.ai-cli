//! Keys and tokens: where they live, how a model points at one without seeing it, where one may be
//! sent, and how a value is taken out of anything that goes back to the model or the screen.
//!
//! The values live only in the secrets file (`secrets.json`, mode 0600, never in the settings) or in
//! environment variables. A model writes `{{secret:ID}}`; the CLI puts the value in at the moment of use,
//! only in the arguments of `http_request` and `run_command`, and only towards hosts bound to that
//! secret.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Placeholders, id normalization, allowed-host (SSRF) checks and redaction live in the
/// shared core (`arce_base::secrets`); they are re-exported here so the rest of the CLI keeps
/// using `crate::secrets::…`.
pub use arce_base::secrets::{env_name, hosts, placeholders, redaction, slug, valid_id};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct StoredSecret {
    pub value: String,
    #[serde(default)]
    pub hosts: Vec<String>,
}

/// The secrets file. Read once; written with owner-only permissions.
#[derive(Clone, Debug, Default)]
pub struct SecretStore {
    pub path: Option<PathBuf>,
    pub items: BTreeMap<String, StoredSecret>,
}

impl SecretStore {
    pub fn load(path: PathBuf) -> SecretStore {
        let items = std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        SecretStore { path: Some(path), items }
    }

    pub fn save(&self) -> anyhow::Result<()> {
        let Some(path) = &self.path else { return Ok(()) };
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let text = serde_json::to_string_pretty(&self.items)?;
        let tmp = path.with_extension("tmp");
        write_private(&tmp, text.as_bytes())?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }

    /// The value of [id]: `ARCE_SECRET_<ID>` in the environment first, then the file.
    pub fn value(&self, id: &str) -> Option<String> {
        if let Ok(v) = std::env::var(env_name(id))
            && !v.is_empty()
        {
            return Some(v);
        }
        self.items.get(id).map(|s| s.value.clone()).filter(|v| !v.is_empty())
    }

    /// Every known value, for redaction (environment ones included).
    pub fn all_values(&self, extra: &BTreeMap<String, String>) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        for id in self.items.keys() {
            if let Some(v) = self.value(id) {
                out.insert(id.clone(), v);
            }
        }
        for (k, v) in extra {
            if !v.is_empty() {
                out.insert(k.clone(), v.clone());
            }
        }
        out
    }
}

/// `ARCE_SECRET_<ID>` with the id upper-cased and anything but letters and digits turned into `_`.
#[cfg(unix)]
fn write_private(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(path)?;
    f.write_all(bytes)
}

#[cfg(not(unix))]
fn write_private(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    std::fs::write(path, bytes)
}

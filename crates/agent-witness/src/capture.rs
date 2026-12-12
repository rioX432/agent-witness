//! Capture-profile configuration (issue #98).
//!
//! The profile that `emit` (and the optional `watch` daemon) persist under is
//! resolved, highest precedence first, from:
//!
//! 1. the `AGENT_WITNESS_CAPTURE` environment variable (`full` / `minimal`);
//! 2. `capture_profile` in `~/.agent-witness/config.json` (written by
//!    `agent-witness capture <profile>`);
//! 3. the default, `full` — the behavior before #98, so nothing changes for an
//!    existing user who configures nothing.
//!
//! An unrecognized value or an unreadable config file fails closed to
//! `minimal` with a warning: when the user's intent cannot be read, the
//! recorder keeps less, not more.

use std::path::{Path, PathBuf};

use agent_witness_core::store::{create_private_dir_all, write_private_temp};
use agent_witness_core::CaptureProfile;
use anyhow::{bail, Context, Result};
use serde::Serialize;
use serde_json::{Map, Value};

/// Environment variable overriding the configured profile.
pub const ENV_CAPTURE: &str = "AGENT_WITNESS_CAPTURE";
/// Config file name under the app home.
pub const CONFIG_FILE: &str = "config.json";
/// Version written to `config.json`.
pub const CONFIG_VERSION: u32 = 1;
/// Config key holding the profile name.
const KEY_CAPTURE: &str = "capture_profile";
/// Config key holding the config version.
const KEY_VERSION: &str = "v";
/// Temporary sibling used to replace the config file atomically.
const CONFIG_TMP_FILE: &str = "config.json.tmp";

/// Where the effective profile came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum ProfileSource {
    /// Nothing configured: the default (`full`).
    Default,
    /// `capture_profile` in the config file.
    ConfigFile {
        /// The file read.
        path: PathBuf,
    },
    /// The `AGENT_WITNESS_CAPTURE` environment variable.
    Env,
}

/// The effective profile, its source, and any fail-closed warning.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ResolvedProfile {
    /// The profile to persist under.
    pub profile: CaptureProfile,
    /// Where it came from.
    pub source: ProfileSource,
    /// Set when an unreadable or unrecognized setting forced `minimal`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

/// Path of the config file under `app_home`.
pub fn config_path(app_home: &Path) -> PathBuf {
    app_home.join(CONFIG_FILE)
}

/// Resolve the profile from an injected environment value and the config file.
pub fn resolve(app_home: &Path, env_value: Option<&str>) -> ResolvedProfile {
    if let Some(value) = env_value.filter(|v| !v.trim().is_empty()) {
        return match CaptureProfile::parse(value) {
            Some(profile) => ResolvedProfile {
                profile,
                source: ProfileSource::Env,
                warning: None,
            },
            None => ResolvedProfile {
                profile: CaptureProfile::Minimal,
                source: ProfileSource::Env,
                warning: Some(format!(
                    "unrecognized {ENV_CAPTURE} value; recording with the minimal profile"
                )),
            },
        };
    }
    let path = config_path(app_home);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return ResolvedProfile {
                profile: CaptureProfile::default(),
                source: ProfileSource::Default,
                warning: None,
            }
        }
        Err(e) => return fail_closed(path, format!("cannot read {CONFIG_FILE}: {e}")),
    };
    let Ok(Value::Object(map)) = serde_json::from_slice::<Value>(&bytes) else {
        return fail_closed(path, format!("{CONFIG_FILE} is not a JSON object"));
    };
    match map.get(KEY_CAPTURE) {
        None => ResolvedProfile {
            profile: CaptureProfile::default(),
            source: ProfileSource::Default,
            warning: None,
        },
        Some(value) => match value.as_str().and_then(CaptureProfile::parse) {
            Some(profile) => ResolvedProfile {
                profile,
                source: ProfileSource::ConfigFile { path },
                warning: None,
            },
            None => fail_closed(path, format!("unrecognized {KEY_CAPTURE} in {CONFIG_FILE}")),
        },
    }
}

fn fail_closed(path: PathBuf, reason: String) -> ResolvedProfile {
    ResolvedProfile {
        profile: CaptureProfile::Minimal,
        source: ProfileSource::ConfigFile { path },
        warning: Some(format!("{reason}; recording with the minimal profile")),
    }
}

/// Resolve using this process's environment.
pub fn resolve_from_env(app_home: &Path) -> ResolvedProfile {
    let env = std::env::var(ENV_CAPTURE).ok();
    resolve(app_home, env.as_deref())
}

/// Persist `profile` in the config file, keeping any other keys. The file and
/// a newly created app home are owner-only on Unix. An existing config that is
/// not a JSON object is left untouched and reported, never overwritten.
pub fn write_profile(app_home: &Path, profile: CaptureProfile) -> Result<PathBuf> {
    let path = config_path(app_home);
    let mut map = match std::fs::read(&path) {
        Ok(bytes) => match serde_json::from_slice::<Value>(&bytes) {
            Ok(Value::Object(map)) => map,
            _ => bail!(
                "{} is not a JSON object; fix or remove it first (left untouched)",
                path.display()
            ),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Map::new(),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    map.insert(KEY_VERSION.to_string(), Value::from(CONFIG_VERSION));
    map.insert(KEY_CAPTURE.to_string(), Value::from(profile.label()));
    create_private_dir_all(app_home)?;
    let tmp = app_home.join(CONFIG_TMP_FILE);
    let mut json = serde_json::to_string_pretty(&Value::Object(map))?;
    json.push('\n');
    write_private_temp(&tmp, json.as_bytes())?;
    std::fs::rename(&tmp, &path).with_context(|| format!("replacing {}", path.display()))?;
    Ok(path)
}

/// One-paragraph description of a profile for `agent-witness capture`.
pub fn describe(profile: CaptureProfile) -> &'static str {
    match profile {
        CaptureProfile::Full => {
            "full: hook payloads are stored as received (prompts, commands, tool input \
             and output, final messages, transcript prose), except waiting/permission \
             signal text. Anything an agent sends or reads can end up in the store."
        }
        CaptureProfile::Minimal => {
            "minimal: only allowlisted metadata is stored (event kind, ids, tool name, \
             cwd, file paths named by a tool, timing and status flags). Prompts, tool \
             input other than file paths, tool output, error text, final messages and \
             transcript prose are omitted and every omission is named. Allowlist \
             minimization is best effort, not a guarantee: kept paths can still be \
             sensitive."
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn default_is_full_when_nothing_is_configured() {
        let tmp = TempDir::new().unwrap();
        let resolved = resolve(tmp.path(), None);
        assert_eq!(resolved.profile, CaptureProfile::Full);
        assert_eq!(resolved.source, ProfileSource::Default);
        assert!(resolved.warning.is_none());
    }

    #[test]
    fn env_overrides_config_and_unknown_values_fail_closed() {
        let tmp = TempDir::new().unwrap();
        write_profile(tmp.path(), CaptureProfile::Minimal).unwrap();
        assert_eq!(
            resolve(tmp.path(), Some("full")).profile,
            CaptureProfile::Full
        );
        let bad = resolve(tmp.path(), Some("everything"));
        assert_eq!(bad.profile, CaptureProfile::Minimal);
        assert!(bad.warning.is_some());
    }

    #[test]
    fn written_config_round_trips_and_keeps_foreign_keys() {
        let tmp = TempDir::new().unwrap();
        std::fs::write(config_path(tmp.path()), r#"{"other":1}"#).unwrap();
        write_profile(tmp.path(), CaptureProfile::Minimal).unwrap();
        let resolved = resolve(tmp.path(), None);
        assert_eq!(resolved.profile, CaptureProfile::Minimal);
        let text = std::fs::read_to_string(config_path(tmp.path())).unwrap();
        assert!(text.contains("\"other\": 1"));
        assert!(text.contains("\"v\": 1"));
    }

    #[test]
    fn corrupt_config_fails_closed_and_is_never_overwritten() {
        let tmp = TempDir::new().unwrap();
        std::fs::write(config_path(tmp.path()), "not json").unwrap();
        let resolved = resolve(tmp.path(), None);
        assert_eq!(resolved.profile, CaptureProfile::Minimal);
        assert!(resolved.warning.is_some());
        assert!(write_profile(tmp.path(), CaptureProfile::Full).is_err());
        assert_eq!(
            std::fs::read_to_string(config_path(tmp.path())).unwrap(),
            "not json"
        );
    }

    #[cfg(unix)]
    #[test]
    fn config_file_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().join("app");
        let path = write_profile(&home, CaptureProfile::Full).unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(&home), 0o700);
    }

    #[cfg(unix)]
    #[test]
    fn leftover_temp_with_a_loose_mode_still_yields_an_owner_only_config() {
        use std::os::unix::fs::PermissionsExt;
        // Arrange: a crash-left temp file readable by everyone.
        let tmp = TempDir::new().unwrap();
        let leftover = tmp.path().join(CONFIG_TMP_FILE);
        std::fs::write(&leftover, b"stale").unwrap();
        std::fs::set_permissions(&leftover, std::fs::Permissions::from_mode(0o644)).unwrap();

        // Act
        let path = write_profile(tmp.path(), CaptureProfile::Minimal).unwrap();

        // Assert
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert!(!leftover.exists());
    }
}

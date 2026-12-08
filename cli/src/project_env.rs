//! The host environment a project's `laravel.toml` is resolved in: this process's environment, then
//! the project's `.env` for what that lacks. `serve` and every console command resolve the manifest
//! through it, so the `APP_KEY` that `laravel-wasi new` writes to `.env` works for all of them.

use std::collections::BTreeSet;
use std::env::VarError;
use std::fs;
use std::path::{Path, PathBuf};

use laravel_wasi_host_core::{ManifestConfig, RemoteConsoleConfig};
use laravel_wasi_manifest::{Manifest, VariableSpec};

type ReadEnv = Box<dyn Fn(&str) -> Result<String, VarError>>;

/// A project's host environment. A manifest variable takes an explicit `--env` override by its
/// guest name first, then its source from this process's environment, then from `.env`.
pub(crate) struct ProjectEnv {
    dotenv: Vec<(String, String)>,
    process: ReadEnv,
}

impl ProjectEnv {
    /// This process's environment, and the `.env` beside `manifest_path`.
    pub(crate) fn load(manifest_path: &Path) -> Self {
        Self::with_process(manifest_path, |name| std::env::var(name))
    }

    /// As [`ProjectEnv::load`], reading the process environment with `process`.
    pub(crate) fn with_process(
        manifest_path: &Path,
        process: impl Fn(&str) -> Result<String, VarError> + 'static,
    ) -> Self {
        let dotenv = fs::read_to_string(project_dir(manifest_path).join(".env"))
            .map(|contents| parse_dotenv(&contents))
            .unwrap_or_default();
        Self {
            dotenv,
            process: Box::new(process),
        }
    }

    /// A host environment variable: this process's, or `.env`'s when this process has none or an
    /// empty one, as CI exports a secret that isn't set.
    pub(crate) fn read(&self, name: &str) -> Result<String, VarError> {
        let dotenv = || {
            self.dotenv
                .iter()
                .rev()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.clone())
        };
        match (self.process)(name) {
            Err(VarError::NotPresent) => dotenv().ok_or(VarError::NotPresent),
            Ok(empty) if empty.is_empty() => Ok(dotenv().unwrap_or(empty)),
            found => found,
        }
    }

    /// Resolves the manifest at `manifest_path` in full, as serving or running its component needs.
    pub(crate) fn manifest_config(
        &self,
        manifest_path: &Path,
        explicit: &[(String, String)],
    ) -> Result<ManifestConfig, String> {
        ManifestConfig::from_file_with_env(
            manifest_path,
            &self.overrides(manifest_path, explicit),
            |name| self.read(name),
        )
        .map_err(|e| format!("{e:#}"))
    }

    /// Resolves only what sending a command to a component served elsewhere needs.
    pub(crate) fn remote_console_config(
        &self,
        manifest_path: &Path,
        explicit: &[(String, String)],
    ) -> Result<RemoteConsoleConfig, String> {
        RemoteConsoleConfig::from_file(
            manifest_path,
            &self.overrides(manifest_path, explicit),
            |name| self.read(name),
        )
        .map_err(|e| format!("{e:#}"))
    }

    /// The guest environment overrides: `explicit`, then each `.env` entry the manifest neither
    /// names in `[variables]` nor reads as a binding's source, with this process's value when it
    /// has one. A manifest variable resolves through its binding, and a source such as an S3 key
    /// stays with the host.
    fn overrides(
        &self,
        manifest_path: &Path,
        explicit: &[(String, String)],
    ) -> Vec<(String, String)> {
        let mut overrides = explicit.to_vec();
        // An unreadable manifest is reported when it is resolved.
        let Some(manifest) = fs::read_to_string(manifest_path)
            .ok()
            .and_then(|text| Manifest::from_toml_str(&text).ok())
        else {
            return overrides;
        };
        let bound = bound_names(&manifest);
        for (name, _) in &self.dotenv {
            if bound.contains(name.as_str()) || overrides.iter().any(|(given, _)| given == name) {
                continue;
            }
            if let Ok(value) = self.read(name) {
                overrides.push((name.clone(), value));
            }
        }
        overrides
    }
}

/// The directory a manifest's relative paths and `.env` are in.
pub(crate) fn project_dir(manifest_path: &Path) -> PathBuf {
    manifest_path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf()
}

/// The `[variables]` names and every host environment variable a binding reads.
fn bound_names(manifest: &Manifest) -> BTreeSet<&str> {
    let mut names: BTreeSet<&str> = manifest.variables.keys().map(String::as_str).collect();
    names.extend(
        manifest
            .variables
            .values()
            .filter_map(|variable| match variable {
                VariableSpec::Detailed(binding) => binding.env.as_deref(),
                VariableSpec::Literal(_) => None,
            }),
    );
    names.extend(
        manifest
            .database
            .values()
            .filter_map(|database| database.url_env.as_deref()),
    );
    for disk in manifest.storage.disks.values() {
        names.extend(
            [
                &disk.access_key_env,
                &disk.secret_key_env,
                &disk.session_token_env,
            ]
            .into_iter()
            .filter_map(|source| source.as_deref()),
        );
    }
    names
}

fn parse_dotenv(contents: &str) -> Vec<(String, String)> {
    let mut vars = Vec::new();
    for raw in contents.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line);
        let Some((key, val)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if key.is_empty() {
            continue;
        }
        let val = val.trim();
        let val = val
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .or_else(|| val.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
            .unwrap_or(val);
        vars.push((key.to_owned(), val.to_owned()));
    }
    vars
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use laravel_wasi_host_core::console;

    use super::*;
    use crate::new::{NewOptions, scaffold};

    fn temp_dir(label: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "laravel-wasi-cli-env-{label}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn unset(_: &str) -> Result<String, VarError> {
        Err(VarError::NotPresent)
    }

    fn guest_env(config: &ManifestConfig) -> BTreeMap<&str, &str> {
        config
            .options
            .env
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect()
    }

    #[test]
    fn a_new_project_s_key_comes_from_its_env_file_without_an_exported_one() {
        let parent = temp_dir("new");
        let project = scaffold(&NewOptions {
            name: "fresh".into(),
            parent_dir: parent.clone(),
            framework_path: None,
            frontend: crate::new::Frontend::default(),
            force: false,
        })
        .unwrap();
        let manifest = project.join("laravel.toml");
        let dotenv = fs::read_to_string(project.join(".env")).unwrap();
        let key = dotenv
            .lines()
            .find_map(|line| line.strip_prefix("APP_KEY="))
            .unwrap()
            .to_owned();

        let env = ProjectEnv::with_process(&manifest, unset);
        let config = env.manifest_config(&manifest, &[]).unwrap();
        assert_eq!(guest_env(&config).get("APP_KEY"), Some(&key.as_str()));
        // The manifest's defaults are a deployment's; the project's `.env` makes it a local one.
        assert_eq!(guest_env(&config).get("APP_ENV"), Some(&"local"));
        assert_eq!(guest_env(&config).get("APP_DEBUG"), Some(&"true"));
        fs::write(project.join(".env"), format!("APP_KEY={key}\n")).unwrap();
        let deployed = ProjectEnv::with_process(&manifest, unset)
            .manifest_config(&manifest, &[])
            .unwrap();
        assert_eq!(guest_env(&deployed).get("APP_ENV"), Some(&"production"));
        assert_eq!(guest_env(&deployed).get("APP_DEBUG"), Some(&"false"));

        let remote = env.remote_console_config(&manifest, &[]).unwrap();
        assert_eq!(remote.env, [("APP_KEY".to_owned(), key)]);
        assert!(console::signing_key(&remote.env).is_ok());

        let _ = fs::remove_dir_all(&parent);
    }

    #[test]
    fn an_aliased_source_found_only_in_the_env_file_resolves() {
        let dir = temp_dir("alias");
        let manifest = dir.join("laravel.toml");
        fs::write(
            &manifest,
            "[app]\nname = 'alias'\n[variables]\nAPP_KEY = { env = 'LOCAL_APP_KEY', secret = true }\n",
        )
        .unwrap();
        fs::write(dir.join(".env"), "LOCAL_APP_KEY=\"from-dotenv\"\n").unwrap();

        let env = ProjectEnv::with_process(&manifest, unset);
        let config = env.manifest_config(&manifest, &[]).unwrap();
        // The source stays with the host: only the variable reaches the guest.
        assert_eq!(
            guest_env(&config),
            BTreeMap::from([("APP_KEY", "from-dotenv")])
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_empty_process_variable_falls_back_to_the_env_file() {
        let dir = temp_dir("empty");
        let manifest = dir.join("laravel.toml");
        fs::write(dir.join(".env"), "APP_KEY=dotenv\n").unwrap();
        let env = ProjectEnv::with_process(&manifest, |name| match name {
            // As CI exports a secret that isn't set.
            "APP_KEY" | "ONLY_EMPTY" => Ok(String::new()),
            _ => Err(VarError::NotPresent),
        });
        assert_eq!(env.read("APP_KEY").as_deref(), Ok("dotenv"));
        assert_eq!(env.read("ONLY_EMPTY").as_deref(), Ok(""));
        assert_eq!(env.read("UNSET"), Err(VarError::NotPresent));
    }

    #[test]
    fn explicit_overrides_beat_the_process_environment_which_beats_the_env_file() {
        let dir = temp_dir("precedence");
        let manifest = dir.join("laravel.toml");
        fs::write(
            &manifest,
            "[app]\nname = 'precedence'\n[variables]\nAPP_KEY = { env = 'APP_KEY' }\nFROM_PROCESS = { env = 'FROM_PROCESS' }\nFROM_DOTENV = { env = 'FROM_DOTENV' }\nLITERAL = 'manifest'\n",
        )
        .unwrap();
        fs::write(
            dir.join(".env"),
            "APP_KEY=dotenv\nFROM_PROCESS=dotenv\nFROM_DOTENV=dotenv\nLITERAL=dotenv\n\
             # Not in the manifest: passed to the guest as before.\n\
             export EXTRA='dotenv'\nSHADOWED=dotenv\n",
        )
        .unwrap();
        let process = |name: &str| match name {
            "APP_KEY" | "FROM_PROCESS" | "SHADOWED" => Ok("process".to_owned()),
            _ => Err(VarError::NotPresent),
        };

        let env = ProjectEnv::with_process(&manifest, process);
        let explicit = [("APP_KEY".to_owned(), "explicit".to_owned())];
        let config = env.manifest_config(&manifest, &explicit).unwrap();
        assert_eq!(
            guest_env(&config),
            BTreeMap::from([
                ("APP_KEY", "explicit"),
                ("EXTRA", "dotenv"),
                ("FROM_DOTENV", "dotenv"),
                ("FROM_PROCESS", "process"),
                ("LITERAL", "manifest"),
                ("SHADOWED", "process"),
            ])
        );

        let config = env.manifest_config(&manifest, &[]).unwrap();
        assert_eq!(guest_env(&config).get("APP_KEY"), Some(&"process"));
        let remote = env.remote_console_config(&manifest, &[]).unwrap();
        assert!(
            remote
                .env
                .contains(&("APP_KEY".to_owned(), "process".to_owned()))
        );

        let _ = fs::remove_dir_all(&dir);
    }
}

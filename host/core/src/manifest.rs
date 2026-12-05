use std::collections::{BTreeMap, btree_map::Entry};
use std::env::VarError;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use laravel_wasi_host_providers::{ConditionalDelete, S3Config};
use laravel_wasi_manifest::{
    AllowedHost, DatabaseDriver, DiskDriver, Manifest, ManifestError, QueueDriver, VariableSpec,
};
use tokio::sync::Semaphore;
use wasmtime::error::Context as _;

use crate::{Limits, Options, Providers, QueueTrigger, ScheduleTrigger, TriggersConfig};

/// The settings the host can use from a `laravel.toml`.
#[derive(Debug)]
pub struct ManifestConfig {
    /// Component path, resolved relative to the manifest when not absolute.
    pub component: Option<PathBuf>,
    /// Resolved guest environment and host limits.
    pub options: Options,
}

impl ManifestConfig {
    /// Loads a manifest and resolves its bindings. Explicit guest environment overrides take
    /// precedence over manifest variables. Only named host environment variables are read, from
    /// this process's environment.
    ///
    /// # Errors
    ///
    /// If the file cannot be read or parsed, or any host setting cannot be resolved.
    pub fn from_file(
        path: impl AsRef<Path>,
        env_overrides: &[(String, String)],
    ) -> wasmtime::Result<Self> {
        Self::from_file_with_env(path, env_overrides, |name| std::env::var(name))
    }

    /// As [`ManifestConfig::from_file`], reading host environment variables with `read_env`, such
    /// as one that falls back to a project's `.env`.
    ///
    /// # Errors
    ///
    /// As [`ManifestConfig::from_file`].
    pub fn from_file_with_env(
        path: impl AsRef<Path>,
        env_overrides: &[(String, String)],
        read_env: impl Fn(&str) -> Result<String, VarError>,
    ) -> wasmtime::Result<Self> {
        let path = path.as_ref();
        let input = std::fs::read_to_string(path)
            .with_context(|| format!("couldn't read manifest `{}`", path.display()))?;
        Self::resolve(path, &input, env_overrides, read_env)
            .with_context(|| format!("manifest `{}`", path.display()))
    }

    fn resolve(
        path: &Path,
        input: &str,
        env_overrides: &[(String, String)],
        read_env: impl Fn(&str) -> Result<String, VarError>,
    ) -> Result<Self, ManifestError> {
        let manifest = Manifest::from_toml_str(input)?;
        let error = |keys: &[&str], message| ManifestError::invalid_at(input, keys, message);
        let component = manifest.app.component.map(|component| {
            path.parent()
                .unwrap_or_else(|| Path::new(""))
                .join(component)
        });
        let memory = usize::try_from(manifest.limits.max_memory_mb)
            .ok()
            .and_then(|mb| mb.checked_mul(1024 * 1024))
            .ok_or_else(|| {
                error(
                    &["limits", "max_memory_mb"],
                    "memory limit is too large for this host",
                )
            })?;
        let concurrent_requests = usize::try_from(manifest.limits.max_concurrent_instances)
            .ok()
            .filter(|&count| count <= Semaphore::MAX_PERMITS)
            .ok_or_else(|| {
                error(
                    &["limits", "max_concurrent_instances"],
                    "instance limit is too large for this host",
                )
            })?;
        let max_body = usize::try_from(manifest.limits.max_body_bytes).map_err(|_| {
            error(
                &["limits", "max_body_bytes"],
                "body limit is too large for this host",
            )
        })?;

        let mut env: BTreeMap<_, _> = env_overrides.iter().cloned().collect();
        for (name, variable) in manifest.variables {
            if env.contains_key(&name) {
                continue;
            }
            let value = resolve_variable(input, &name, variable, &read_env)?;
            env.insert(name, value);
        }
        let base = path.parent().unwrap_or_else(|| Path::new(""));
        let mut providers = Providers::default();
        for (name, database) in &manifest.database {
            if database.driver == DatabaseDriver::Sqlite {
                let file = database
                    .path
                    .clone()
                    .unwrap_or_else(|| format!(".laravel/database/{name}.sqlite"));
                providers.sqlite(name, base.join(file)).map_err(|problem| {
                    ManifestError::invalid_at(input, &["database", name], problem)
                })?;
            }
        }
        for (label, store) in &manifest.kv {
            let file = store
                .path
                .clone()
                .unwrap_or_else(|| format!(".laravel/kv/{label}.sqlite"));
            providers
                .kv(label, base.join(file))
                .map_err(|problem| ManifestError::invalid_at(input, &["kv", label], problem))?;
        }
        for (name, disk) in &manifest.storage.disks {
            match disk.driver {
                DiskDriver::Local | DiskDriver::Blob => {
                    let root = disk
                        .root
                        .clone()
                        .unwrap_or_else(|| format!(".laravel/storage/{name}"));
                    providers
                        .directory_disk(name, base.join(root))
                        .map_err(|problem| {
                            ManifestError::invalid_at(input, &["storage", "disks", name], problem)
                        })?;
                }
                DiskDriver::S3 => {
                    let secret = |field: &str, source: &str| {
                        read_env(source).map_err(|problem| {
                            let reason = match problem {
                                VarError::NotPresent => "is not set",
                                VarError::NotUnicode(_) => "is not Unicode",
                            };
                            ManifestError::invalid_at(
                                input,
                                &["storage", "disks", name, field],
                                format!(
                                    "disk `{name}`: host environment variable `{source}` {reason}"
                                ),
                            )
                        })
                    };
                    let required = |field| {
                        let source = match field {
                            "access_key_env" => &disk.access_key_env,
                            _ => &disk.secret_key_env,
                        };
                        secret(field, source.as_deref().expect("validated S3 disk"))
                    };
                    providers.s3_disk(
                        name,
                        S3Config {
                            bucket: disk.bucket.clone().expect("validated S3 disk"),
                            region: disk.region.clone(),
                            endpoint: disk.endpoint.clone(),
                            path_style: disk.path_style,
                            access_key: required("access_key_env")?,
                            secret_key: required("secret_key_env")?,
                            session_token: disk
                                .session_token_env
                                .as_deref()
                                .map(|source| secret("session_token_env", source))
                                .transpose()?,
                            conditional_delete: match disk.conditional_delete {
                                None => ConditionalDelete::Probe,
                                Some(laravel_wasi_manifest::ConditionalDelete::Enforced) => {
                                    ConditionalDelete::Enforced
                                }
                                Some(laravel_wasi_manifest::ConditionalDelete::BestEffort) => {
                                    ConditionalDelete::BestEffort
                                }
                            },
                        },
                    );
                }
                // R2 buckets are bound by Workers; this host serves none.
                DiskDriver::R2 => {}
            }
        }
        for (name, database) in manifest.database {
            if database.driver != DatabaseDriver::Postgres {
                continue;
            }
            let source = database.url_env.expect("validated PostgreSQL URL binding");
            if let Entry::Vacant(entry) = env.entry(source) {
                let source = entry.key();
                let value = read_env(source).map_err(|problem| {
                    let reason = match problem {
                        VarError::NotPresent => "is not set",
                        VarError::NotUnicode(_) => "is not Unicode",
                    };
                    ManifestError::invalid_at(
                        input,
                        &["database", &name, "url_env"],
                        format!("database `{name}`: host environment variable `{source}` {reason}"),
                    )
                })?;
                entry.insert(value);
            }
        }
        for (name, value) in &env {
            providers.variable(name, value.clone());
        }
        let triggers = TriggersConfig {
            queue: manifest
                .queue
                .filter(|queue| queue.driver == QueueDriver::Database)
                .map(|queue| QueueTrigger {
                    poll_interval: Duration::from_millis(queue.poll_interval_ms),
                    max_jobs: queue.max_jobs,
                    max_time_ms: queue.max_time_ms,
                    connection: Some("database".into()),
                    queues: Vec::new(),
                }),
            schedule: manifest
                .schedule
                .filter(|schedule| schedule.enabled)
                .map(|schedule| ScheduleTrigger {
                    tick_interval: Duration::from_secs(schedule.tick_interval_secs),
                }),
        };
        Ok(Self {
            component,
            options: Options {
                env: env.into_iter().collect(),
                providers: Arc::new(providers),
                assets_dir: manifest.app.assets_dir.map(|dir| base.join(dir)),
                triggers,
                allowed_hosts: manifest
                    .outbound
                    .allowed_hosts
                    .iter()
                    .map(|entry| AllowedHost::parse(entry).expect("validated allowed host"))
                    .collect(),
                limits: Limits {
                    memory,
                    request: Duration::from_millis(manifest.limits.request_timeout_ms),
                    concurrent_requests,
                    max_body: Some(max_body),
                    ..Limits::default()
                },
                ..Options::default()
            },
        })
    }
}

/// What sending a command to a component served elsewhere needs from a `laravel.toml`: the
/// variables the console bridge's signing key comes from, and the request limit. Nothing else is
/// resolved, so a binding only the serving host needs can't fail it.
pub struct RemoteConsoleConfig {
    /// The explicit overrides and, when they have neither key, `LARAVEL_WASI_INTERNAL_KEY` from
    /// `[variables]`, or `APP_KEY` when that isn't there.
    pub env: Vec<(String, String)>,
    /// `limits.request_timeout_ms`.
    pub request: Duration,
}

impl std::fmt::Debug for RemoteConsoleConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteConsoleConfig")
            .field(
                "env_names",
                &self.env.iter().map(|(name, _)| name).collect::<Vec<_>>(),
            )
            .field("request", &self.request)
            .finish()
    }
}

impl RemoteConsoleConfig {
    /// Loads a manifest and resolves only its `LARAVEL_WASI_INTERNAL_KEY` variable, or its `APP_KEY`
    /// when that one isn't in the manifest, as [`ManifestConfig::from_file`] would, reading host
    /// environment variables with `read_env`. Explicit guest environment overrides take precedence
    /// over manifest variables, and one of either key over both of the manifest's: an explicit
    /// `APP_KEY` signs the request though the manifest has an internal key.
    ///
    /// # Errors
    ///
    /// If the file cannot be read or parsed, or the variable can't be resolved: an internal key
    /// that can't be is an error, not a reason to sign with `APP_KEY`.
    pub fn from_file(
        path: impl AsRef<Path>,
        env_overrides: &[(String, String)],
        read_env: impl Fn(&str) -> Result<String, VarError>,
    ) -> wasmtime::Result<Self> {
        let path = path.as_ref();
        let input = std::fs::read_to_string(path)
            .with_context(|| format!("couldn't read manifest `{}`", path.display()))?;
        Self::resolve(&input, env_overrides, read_env)
            .with_context(|| format!("manifest `{}`", path.display()))
    }

    fn resolve(
        input: &str,
        env_overrides: &[(String, String)],
        read_env: impl Fn(&str) -> Result<String, VarError>,
    ) -> Result<Self, ManifestError> {
        let mut manifest = Manifest::from_toml_str(input)?;
        let mut env = env_overrides.to_vec();
        // The variables `console::signing_key` reads, in its order: with the first, the request is
        // signed without `APP_KEY`, so that one isn't resolved and can't fail. Either given
        // explicitly is the key of the host the command goes to, which this manifest's own, for
        // the component served from it, must not replace.
        let keys = ["LARAVEL_WASI_INTERNAL_KEY", "APP_KEY"];
        let explicit = env.iter().any(|(name, _)| keys.contains(&name.as_str()));
        for name in keys.into_iter().filter(|_| !explicit) {
            if !env.iter().any(|(variable, _)| variable == name) {
                let Some(variable) = manifest.variables.remove(name) else {
                    continue;
                };
                let value = resolve_variable(input, name, variable, &read_env)?;
                env.push((name.to_owned(), value));
            }
            break;
        }
        Ok(Self {
            env,
            request: Duration::from_millis(manifest.limits.request_timeout_ms),
        })
    }
}

/// The value of `[variables].<name>`: its literal, its host environment variable, or its default.
fn resolve_variable(
    input: &str,
    name: &str,
    variable: VariableSpec,
    read_env: &impl Fn(&str) -> Result<String, VarError>,
) -> Result<String, ManifestError> {
    Ok(match variable {
        VariableSpec::Literal(value) => value,
        VariableSpec::Detailed(binding) => match binding.env {
            Some(source) => match read_env(&source) {
                Ok(value) => value,
                Err(VarError::NotPresent) => binding.default.ok_or_else(|| {
                    ManifestError::invalid_at(
                        input,
                        &["variables", name, "env"],
                        format!("variable `{name}` requires host environment variable `{source}`"),
                    )
                })?,
                Err(VarError::NotUnicode(_)) => {
                    return Err(ManifestError::invalid_at(
                        input,
                        &["variables", name, "env"],
                        format!("host environment variable `{source}` for `{name}` is not Unicode"),
                    ));
                }
            },
            None => binding
                .default
                .expect("validated variable has an env or default"),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_only_named_variables_database_urls_and_limits() {
        let source = r#"
[app]
name = "test"
component = "build/app.wasm"

[variables]
APP_ENV = "production"
APP_KEY = { env = "UNSET", secret = true }
APP_NAME = { env = "NAME", default = "fallback" }
FALLBACK = { env = "UNSET", default = "use-default" }
DATABASE_URL = { env = "TEST_URL" }

[database.default]
driver = "postgres"
url_env = "DATABASE_URL"

[database.reporting]
driver = "postgres"
url_env = "REPORTING_URL"

[outbound]
allowed_hosts = ["postgres://db.internal", "https://api.resend.com"]

[limits]
max_memory_mb = 256
max_concurrent_instances = 8
request_timeout_ms = 1250
max_body_bytes = 2048
"#;
        let config = ManifestConfig::resolve(
            Path::new("site/laravel.toml"),
            source,
            &[("APP_KEY".into(), "override-test-key".into())],
            |name| match name {
                "NAME" => Ok("test-app".into()),
                "TEST_URL" => Ok("test-db-url".into()),
                "REPORTING_URL" => Ok("test-reporting-url".into()),
                "UNSET" => Err(VarError::NotPresent),
                _ => panic!("unexpected environment lookup: {name}"),
            },
        )
        .unwrap();
        assert_eq!(
            config.component.as_deref(),
            Some(Path::new("site/build/app.wasm"))
        );
        assert!(!format!("{config:?}").contains("override-test-key"));
        assert!(!format!("{config:?}").contains("test-reporting-url"));
        assert!(!config.options.network);
        let hosts: Vec<_> = config
            .options
            .allowed_hosts
            .iter()
            .map(|host| (host.host.as_str(), host.port))
            .collect();
        assert_eq!(hosts, [("db.internal", 5432), ("api.resend.com", 443)]);
        let limits = config.options.limits;
        assert_eq!(limits.memory, 256 * 1024 * 1024);
        assert_eq!(limits.concurrent_requests, 8);
        assert_eq!(limits.request, Duration::from_millis(1250));
        assert_eq!(limits.max_body, Some(2048));
        assert_eq!(
            config
                .options
                .env
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect::<BTreeMap<_, _>>(),
            BTreeMap::from([
                ("APP_ENV", "production"),
                ("APP_KEY", "override-test-key"),
                ("APP_NAME", "test-app"),
                ("DATABASE_URL", "test-db-url"),
                ("FALLBACK", "use-default"),
                ("REPORTING_URL", "test-reporting-url"),
            ]),
        );
    }

    #[test]
    fn disks_are_directories_beside_the_manifest_or_buckets_with_host_keys() {
        let dir = std::env::temp_dir().join(format!("laravel-wasi-disks-{}", std::process::id()));
        let source = "[app]\nname = 'test'\n[storage.disks.local]\ndriver = 'local'\n[storage.disks.files]\ndriver = 'blob'\nroot = 'files'\n[storage.disks.s3]\ndriver = 's3'\nbucket = 'uploads'\nendpoint = 'http://127.0.0.1:9000'\npath_style = true\naccess_key_env = 'KEY'\nsecret_key_env = 'SECRET'\n[storage.disks.r2]\ndriver = 'r2'\nbucket = 'uploads'\n";
        let read = |name: &str| match name {
            "KEY" => Ok("test-access-key".to_owned()),
            "SECRET" => Ok("test-secret-key".to_owned()),
            _ => Err(VarError::NotPresent),
        };
        let config = ManifestConfig::resolve(&dir.join("laravel.toml"), source, &[], read).unwrap();
        for directory in [".laravel/storage/local", "files"] {
            assert!(dir.join(directory).is_dir(), "{directory} was not created");
        }
        let providers = format!("{:?}", config.options.providers);
        assert!(providers.contains("uploads"), "{providers}");
        assert!(!providers.contains("r2"), "{providers}");
        assert!(!providers.contains("test-access-key") && !providers.contains("test-secret-key"));
        assert!(config.options.env.is_empty(), "S3 keys reached the guest");

        let error =
            ManifestConfig::resolve(&dir.join("laravel.toml"), source, &[], |name| match name {
                "KEY" => Ok("key".to_owned()),
                _ => Err(VarError::NotPresent),
            })
            .unwrap_err()
            .to_string();
        assert!(
            error.starts_with("invalid laravel.toml: line 14, column 18: disk `s3`: host environment variable `SECRET` is not set"),
            "{error}"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn sqlite_databases_and_kv_stores_are_files_beside_the_manifest() {
        let dir =
            std::env::temp_dir().join(format!("laravel-wasi-providers-{}", std::process::id()));
        let source = "[app]\nname = 'test'\n[database.default]\ndriver = 'sqlite'\n[database.reports]\ndriver = 'sqlite'\npath = 'data/reports.db'\n[kv.cache]\n";
        let config = ManifestConfig::resolve(&dir.join("laravel.toml"), source, &[], |_| {
            Err(VarError::NotPresent)
        })
        .unwrap();
        for file in [
            ".laravel/database/default.sqlite",
            "data/reports.db",
            ".laravel/kv/cache.sqlite",
        ] {
            assert!(dir.join(file).is_file(), "{file} was not created");
        }
        let providers = format!("{:?}", config.options.providers);
        assert!(
            providers.contains("reports") && providers.contains("cache"),
            "{providers}"
        );

        // A path that is a directory can't be a database, and the error points to its binding.
        let source = "[app]\nname = 'test'\n[kv.cache]\npath = 'data'\n";
        let error = ManifestConfig::resolve(&dir.join("laravel.toml"), source, &[], |_| {
            Err(VarError::NotPresent)
        })
        .unwrap_err()
        .to_string();
        assert!(
            error.starts_with("invalid laravel.toml: line 3, column 1: key-value store `cache`"),
            "{error}"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_remote_console_resolves_only_the_key_variables_and_the_request_limit() {
        let source = r#"
[app]
name = "test"

[variables]
APP_KEY = { env = "KEY", default = "default-key" }
LARAVEL_WASI_INTERNAL_KEY = "literal-internal-key"
DATABASE_URL = { env = "UNSET", secret = true }

[database.default]
driver = "postgres"
url_env = "DATABASE_URL"

[database.local]
driver = "sqlite"

[limits]
request_timeout_ms = 1250
"#;
        let only_key = |name: &str| match name {
            "KEY" => Err(VarError::NotPresent),
            _ => panic!("unexpected environment lookup: {name}"),
        };
        // With an internal key, `APP_KEY` isn't looked up at all.
        let config = RemoteConsoleConfig::resolve(source, &[], |name| {
            panic!("unexpected environment lookup: {name}")
        })
        .unwrap();
        assert_eq!(config.request, Duration::from_millis(1250));
        assert_eq!(
            config.env,
            [(
                "LARAVEL_WASI_INTERNAL_KEY".into(),
                "literal-internal-key".into()
            )]
        );
        assert!(!format!("{config:?}").contains("literal-internal-key"));
        let without_internal = source.replace("LARAVEL_WASI_INTERNAL_KEY = ", "OTHER = ");
        let config = RemoteConsoleConfig::resolve(&without_internal, &[], only_key).unwrap();
        assert_eq!(config.env, [("APP_KEY".into(), "default-key".into())]);

        // An explicit `APP_KEY` is the remote host's: the manifest's internal key doesn't replace it.
        let overrides = [("APP_KEY".to_owned(), "override-key".to_owned())];
        let config = RemoteConsoleConfig::resolve(source, &overrides, |name| {
            panic!("unexpected environment lookup: {name}")
        })
        .unwrap();
        assert_eq!(config.env, overrides);
        assert_eq!(config.request, Duration::from_millis(1250));
        assert!(
            config
                .env
                .contains(&("APP_KEY".into(), "override-key".into()))
        );
        assert!(
            !config
                .env
                .contains(&("APP_KEY".into(), "default-key".into()))
        );

        let required = "[app]\nname = 'test'\n[variables]\nAPP_KEY = { env = 'UNSET' }\n";
        let error =
            RemoteConsoleConfig::resolve(required, &[], |_| Err(VarError::NotPresent)).unwrap_err();
        assert_eq!(
            error.to_string(),
            "invalid laravel.toml: line 4, column 19: variable `APP_KEY` requires host environment variable `UNSET`"
        );
        // An internal key given with `--env` signs the request, whatever `APP_KEY` requires.
        let overrides = [("LARAVEL_WASI_INTERNAL_KEY".to_owned(), "k".repeat(32))];
        let config = RemoteConsoleConfig::resolve(required, &overrides, |name| {
            panic!("unexpected environment lookup: {name}")
        })
        .unwrap();
        assert_eq!(config.env, overrides);
        // One the manifest requires and can't resolve is an error, not a reason to use `APP_KEY`.
        let both = "[app]\nname = 'test'\n[variables]\nAPP_KEY = 'key'\nLARAVEL_WASI_INTERNAL_KEY = { env = 'UNSET' }\n";
        let error =
            RemoteConsoleConfig::resolve(both, &[], |_| Err(VarError::NotPresent)).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("`LARAVEL_WASI_INTERNAL_KEY` requires host environment variable `UNSET`"),
            "{error}"
        );
    }

    #[test]
    fn unresolved_bindings_report_their_location_without_values() {
        for (input, diagnostic) in [
            (
                "[app]\nname = 'test'\n[variables]\nKEY = { env = 'UNSET', secret = true }\n",
                "invalid laravel.toml: line 4, column 15: variable `KEY` requires host environment variable `UNSET`",
            ),
            (
                "[app]\nname = 'test'\n[database.reporting]\ndriver = 'postgres'\nurl_env = 'UNSET'\n",
                "invalid laravel.toml: line 5, column 11: database `reporting`: host environment variable `UNSET` is not set",
            ),
            // Beside a bare manifest name, an empty path would be SQLite's private temporary database.
            (
                "[app]\nname = 'test'\n[database.default]\ndriver = 'sqlite'\npath = ''\n",
                "invalid laravel.toml: line 5, column 8: database.default.path must not be empty; leave it out for the default",
            ),
            (
                "[app]\nname = 'test'\n[kv.default]\npath = ''\n",
                "invalid laravel.toml: line 4, column 8: kv.default.path must not be empty; leave it out for the default",
            ),
        ] {
            let error = ManifestConfig::resolve(Path::new("laravel.toml"), input, &[], |_| {
                Err(VarError::NotPresent)
            })
            .unwrap_err();
            assert_eq!(error.to_string(), diagnostic);
        }
    }

    #[test]
    fn triggers_resolve_database_queue_and_enabled_schedule() {
        let enabled = "\
[app]
name = 'test'

[queue]
driver = 'database'
poll_interval_ms = 250
max_jobs = 5
max_time_ms = 5000

[schedule]
enabled = true
tick_interval_secs = 15
";
        let config = ManifestConfig::resolve(Path::new("laravel.toml"), enabled, &[], |_| {
            Err(VarError::NotPresent)
        })
        .unwrap();
        assert_eq!(
            config.options.triggers,
            TriggersConfig {
                queue: Some(QueueTrigger {
                    poll_interval: Duration::from_millis(250),
                    max_jobs: 5,
                    max_time_ms: 5_000,
                    connection: Some("database".into()),
                    queues: Vec::new(),
                }),
                schedule: Some(ScheduleTrigger {
                    tick_interval: Duration::from_secs(15),
                }),
            }
        );

        let disabled = "\
[app]
name = 'test'

[queue]
driver = 'sync'

[schedule]
enabled = false
";
        let config = ManifestConfig::resolve(Path::new("laravel.toml"), disabled, &[], |_| {
            Err(VarError::NotPresent)
        })
        .unwrap();
        assert!(!config.options.triggers.is_enabled());
    }
}

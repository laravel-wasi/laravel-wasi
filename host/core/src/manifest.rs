use std::collections::{BTreeMap, btree_map::Entry};
use std::env::VarError;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use laravel_wasi_manifest::{AllowedHost, DatabaseDriver, Manifest, ManifestError, VariableSpec};
use tokio::sync::Semaphore;
use wasmtime::error::Context as _;

use crate::{Limits, Options, Providers};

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
    /// precedence over manifest variables. Only named host environment variables are read.
    ///
    /// # Errors
    ///
    /// If the file cannot be read or parsed, or any host setting cannot be resolved.
    pub fn from_file(
        path: impl AsRef<Path>,
        env_overrides: &[(String, String)],
    ) -> wasmtime::Result<Self> {
        let path = path.as_ref();
        let input = std::fs::read_to_string(path)
            .with_context(|| format!("couldn't read manifest `{}`", path.display()))?;
        Self::resolve(path, &input, env_overrides, |name| std::env::var(name))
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
            let value = match variable {
                VariableSpec::Literal(value) => value,
                VariableSpec::Detailed(binding) => match binding.env {
                    Some(source) => match read_env(&source) {
                        Ok(value) => value,
                        Err(VarError::NotPresent) => binding.default.ok_or_else(|| {
                            ManifestError::invalid_at(input, &["variables", &name, "env"],
                                format!("variable `{name}` requires host environment variable `{source}`"))
                        })?,
                        Err(VarError::NotUnicode(_)) => {
                            return Err(ManifestError::invalid_at(input, &["variables", &name, "env"],
                                format!("host environment variable `{source}` for `{name}` is not Unicode")));
                        }
                    },
                    None => binding.default.expect("validated variable has an env or default"),
                },
            };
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
        Ok(Self {
            component,
            options: Options {
                env: env.into_iter().collect(),
                providers: Arc::new(providers),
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
}

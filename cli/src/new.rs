//! `laravel-wasi new <name>` — scaffolds a new Laravel-WASI application ready to build and serve.

use std::fs;
use std::path::{Path, PathBuf};

use base64::Engine as _;

const USAGE: &str = "\
Usage: laravel-wasi new <name> [options]

Scaffolds a new Laravel-WASI application with laravel.toml, embedded views,
migrations, seeders, Inertia middleware, and a sample console command.

Options:
  --path <dir>              Parent directory to create <name> in [default: .]
  --framework-path <path>   Point Cargo.toml at a local laravel-wasi/rust-framework checkout
  --force                   Overwrite files if the target directory already exists
                            (an existing .env, and its APP_KEY, is kept)
  -h, --help                Show this help";

/// Options for scaffolding a new project.
#[derive(Debug, Clone)]
pub struct NewOptions {
    pub name: String,
    pub parent_dir: PathBuf,
    pub framework_path: Option<PathBuf>,
    pub force: bool,
}

pub fn run(args: &[String]) -> Result<(), String> {
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{USAGE}");
        return Ok(());
    }

    let mut name = None;
    let mut parent_dir = PathBuf::from(".");
    let mut framework_path = None;
    let mut force = false;

    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        let next = |i: &mut usize, flag: &str| -> Result<String, String> {
            *i += 1;
            args.get(*i)
                .cloned()
                .ok_or_else(|| format!("`{flag}` requires a value"))
        };
        match arg.as_str() {
            "--path" => parent_dir = PathBuf::from(next(&mut i, "--path")?),
            "--framework-path" => {
                framework_path = Some(PathBuf::from(next(&mut i, "--framework-path")?))
            }
            "--force" => force = true,
            flag if flag.starts_with('-') => return Err(format!("unknown option `{flag}`")),
            positional if name.is_none() => name = Some(positional.to_owned()),
            extra => return Err(format!("unexpected argument `{extra}`")),
        }
        i += 1;
    }

    let name = name.ok_or_else(|| format!("missing project name\n\n{USAGE}"))?;
    let kept_dotenv = parent_dir.join(&name).join(".env").exists();
    let dir = scaffold(&NewOptions {
        name,
        parent_dir,
        framework_path,
        force,
    })?;

    println!("Created Laravel-WASI application in {}", dir.display());
    if kept_dotenv {
        println!(
            "Kept the existing {} and its APP_KEY, so what it encrypted stays readable",
            dir.join(".env").display()
        );
    }
    println!();
    println!("Next steps:");
    println!("  cd {}", dir.display());
    println!("  laravel-wasi serve");
    Ok(())
}

/// Scaffolds a new project directory and returns its path.
pub fn scaffold(opts: &NewOptions) -> Result<PathBuf, String> {
    validate_app_name(&opts.name)?;
    let dir = opts.parent_dir.join(&opts.name);
    if dir.exists() && !opts.force {
        return Err(format!(
            "directory `{}` already exists (pass `--force` to overwrite)",
            dir.display()
        ));
    }

    let app_key = generate_app_key()?;
    let bin_name = opts.name.clone();
    let framework_dep = match &opts.framework_path {
        Some(path) => {
            let escaped = path
                .display()
                .to_string()
                .replace('\\', "\\\\")
                .replace('"', "\\\"");
            format!("path = \"{escaped}\"")
        }
        None => {
            "git = \"https://github.com/laravel-wasi/rust-framework\", branch = \"wasi\"".to_owned()
        }
    };

    let files: Vec<(&str, String)> = vec![
        (
            "Cargo.toml",
            format!(
                "[package]\n\
                 name = \"{bin_name}\"\n\
                 version = \"0.1.0\"\n\
                 edition = \"2024\"\n\
                 publish = false\n\n\
                 [lib]\n\
                 name = \"app\"\n\
                 path = \"src/lib.rs\"\n\n\
                 [[bin]]\n\
                 name = \"{bin_name}\"\n\
                 path = \"src/main.rs\"\n\n\
                 [dependencies]\n\
                 laravel = {{ package = \"laravel-rust\", {framework_dep} }}\n\
                 serde = {{ version = \"1\", features = [\"derive\"] }}\n\
                 serde_json = \"1\"\n\n\
                 [workspace]\n"
            ),
        ),
        (
            "laravel.toml",
            format!(
                "[app]\n\
                 name = \"{bin_name}\"\n\
                 component = \"target/wasm32-wasip2/release/{bin_name}.wasm\"\n\
                 assets_dir = \"public/build\"\n\n\
                 [build]\n\
                 default_target = \"wasi\"\n\
                 profile = \"release\"\n\
                 watch = [\"src\", \"resources\", \"Cargo.toml\", \"laravel.toml\"]\n\n\
                 [variables]\n\
                 APP_NAME = \"{bin_name}\"\n\
                 # Safe when unset, as on a deployment; `.env` sets them for development.\n\
                 APP_ENV = {{ env = \"APP_ENV\", default = \"production\" }}\n\
                 APP_DEBUG = {{ env = \"APP_DEBUG\", default = \"false\" }}\n\
                 APP_KEY = {{ env = \"APP_KEY\", secret = true }}\n\n\
                 [limits]\n\
                 max_memory_mb = 256\n\
                 request_timeout_ms = 30000\n"
            ),
        ),
        (
            ".env",
            format!("APP_KEY={app_key}\nAPP_ENV=local\nAPP_DEBUG=true\n"),
        ),
        (
            ".env.example",
            "APP_KEY=\nAPP_ENV=local\nAPP_DEBUG=true\n".to_owned(),
        ),
        (
            ".gitignore",
            "/target\n/.laravel\n/node_modules\n/build\n.env\n".to_owned(),
        ),
        (
            "src/main.rs",
            "laravel::main!(app::app::configure());\n".to_owned(),
        ),
        (
            "src/lib.rs",
            "pub mod app;\n\
             pub mod console;\n\
             pub mod http;\n\
             pub mod models;\n\
             pub mod routes;\n"
                .to_owned(),
        ),
        (
            "src/app.rs",
            "use laravel::Application;\n\
             use laravel::foundation::ApplicationBuilder;\n\n\
             use crate::http::middleware::handle_inertia_requests::HandleInertiaRequests;\n\
             use crate::routes;\n\n\
             pub fn configure() -> ApplicationBuilder {\n\
             \x20   Application::configure()\n\
             \x20       .with_views(|views, _| {\n\
             \x20           views\n\
             \x20               .embed(laravel::embed!(\"resources/views\"))\n\
             \x20               .vite_manifest(include_bytes!(\"../public/build/manifest.json\"));\n\
             \x20       })\n\
             \x20       .with_middleware(|middleware, _| {\n\
             \x20           middleware.web(|web| {\n\
             \x20               web.append(laravel::inertia::middleware(HandleInertiaRequests));\n\
             \x20           });\n\
             \x20       })\n\
             \x20       .with_routing(|routing, _| {\n\
             \x20           routing\n\
             \x20               .web(routes::web::routes)\n\
             \x20               .api(routes::api::routes);\n\
             \x20       })\n\
             }\n"
                .to_owned(),
        ),
        (
            "src/routes/mod.rs",
            "pub mod api;\npub mod web;\n".to_owned(),
        ),
        (
            "src/routes/web.rs",
            "use laravel::routing::Router;\n\n\
             use crate::http::handlers::welcome;\n\n\
             pub fn routes(route: &mut Router) {\n\
             \x20   route.get(\"/\", welcome::show);\n\
             }\n"
                .to_owned(),
        ),
        (
            "src/routes/api.rs",
            "use laravel::routing::Router;\n\n\
             pub fn routes(route: &mut Router) {\n\
             \x20   route.get(\"/health\", || async { \"ok\" });\n\
             }\n"
                .to_owned(),
        ),
        (
            "src/http/mod.rs",
            "pub mod handlers;\npub mod middleware;\n".to_owned(),
        ),
        (
            "src/http/handlers/mod.rs",
            "pub mod welcome;\n".to_owned(),
        ),
        (
            "src/http/handlers/welcome.rs",
            "use laravel::prelude::*;\n\n\
             pub async fn show() -> impl IntoResponse {\n\
             \x20   laravel::inertia::render(\n\
             \x20       \"Welcome\",\n\
             \x20       laravel::inertia::props! {\n\
             \x20           laravelVersion => laravel::VERSION,\n\
             \x20       },\n\
             \x20   )\n\
             }\n"
                .to_owned(),
        ),
        (
            "src/http/middleware/mod.rs",
            "pub mod handle_inertia_requests;\n".to_owned(),
        ),
        (
            "src/http/middleware/handle_inertia_requests.rs",
            "use laravel::http::Request;\n\n\
             pub struct HandleInertiaRequests;\n\n\
             impl laravel::inertia::Middleware for HandleInertiaRequests {\n\
             \x20   async fn share(&self, _: &Request) -> laravel::Result<laravel::inertia::Props> {\n\
             \x20       Ok(laravel::inertia::props! {\n\
             \x20           name => laravel::config().app.name.clone(),\n\
             \x20       })\n\
             \x20   }\n\
             }\n"
                .to_owned(),
        ),
        (
            "src/models/mod.rs",
            "// Add models here, e.g. `laravel-wasi make:model Post --migration --factory`.\n"
                .to_owned(),
        ),
        (
            "src/console/mod.rs",
            "pub mod inspire;\n".to_owned(),
        ),
        (
            "src/console/inspire.rs",
            "use laravel::console::{Console, command};\n\n\
             #[command(\"inspire\")]\n\
             pub async fn inspire(console: &mut Console) {\n\
             \x20   console.line(\"Simplicity is the essence of happiness.\");\n\
             }\n"
                .to_owned(),
        ),
        (
            "resources/views/app.html",
            "<!DOCTYPE html>\n\
             <html lang=\"en\">\n\
             <head>\n\
             \x20   <meta charset=\"utf-8\">\n\
             \x20   <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
             \x20   <title>{{ page.props.name }}</title>\n\
             \x20   {{ vite(\"resources/js/app.js\") }}\n\
             \x20   {{ inertia_head }}\n\
             </head>\n\
             <body>\n\
             \x20   {{ inertia }}\n\
             </body>\n\
             </html>\n"
                .to_owned(),
        ),
        (
            "public/build/manifest.json",
            "{\n\
             \x20 \"resources/js/app.js\": {\n\
             \x20   \"file\": \"assets/app.js\",\n\
             \x20   \"src\": \"resources/js/app.js\",\n\
             \x20   \"isEntry\": true\n\
             \x20 }\n\
             }\n"
                .to_owned(),
        ),
        (
            "public/build/assets/app.js",
            "// Frontend bundle placeholder (replace with Vite build output).\n".to_owned(),
        ),
    ];

    for (rel, content) in files {
        let full = dir.join(rel);
        if rel == ".env" {
            // Replacing it would replace the key, and lose what the old one encrypted.
            if !full.exists() {
                write_secret_file(&full, &content)?;
            }
            continue;
        }
        write_new_file(&full, &content)?;
    }

    Ok(dir)
}

fn validate_app_name(name: &str) -> Result<(), String> {
    if name.trim().is_empty() {
        return Err("project name must not be empty".into());
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(format!(
            "project name `{name}` may only contain ASCII letters, digits, `-`, and `_`"
        ));
    }
    if name.starts_with('-') || name.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        return Err(format!(
            "project name `{name}` must start with an ASCII letter or `_`"
        ));
    }
    Ok(())
}

fn generate_app_key() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| format!("failed to generate APP_KEY: {e}"))?;
    Ok(format!(
        "base64:{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    ))
}

fn write_new_file(path: &Path, content: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("couldn't create `{}`: {e}", parent.display()))?;
    }
    fs::write(path, content).map_err(|e| format!("couldn't write `{}`: {e}", path.display()))
}

/// Creates a file only its owner can read, on Unix.
fn write_secret_file(path: &Path, content: &str) -> Result<(), String> {
    use std::io::Write as _;

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("couldn't create `{}`: {e}", parent.display()))?;
    }
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options
        .open(path)
        .and_then(|mut file| file.write_all(content.as_bytes()))
        .map_err(|e| format!("couldn't write `{}`: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::validate_app_name;

    #[test]
    fn validates_names() {
        assert!(validate_app_name("my-app").is_ok());
        assert!(validate_app_name("blog_2").is_ok());
        assert!(validate_app_name("").is_err());
        assert!(validate_app_name("123app").is_err());
        assert!(validate_app_name("bad/name").is_err());
    }
}

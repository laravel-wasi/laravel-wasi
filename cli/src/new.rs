//! `laravel-wasi new <name>` — scaffolds a new Laravel-WASI application ready to build and serve.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use base64::Engine as _;

const USAGE: &str = "\
Usage: laravel-wasi new <name> [options]

Scaffolds a new Laravel-WASI application with laravel.toml, routes, migrations,
a sample console command, and your chosen frontend stack.

Options:
  --frontend <stack>        Frontend stack: inertia-react (default), inertia-vue,
                            inertia-svelte, or topcoat
  --path <dir>              Parent directory to create <name> in [default: .]
  --framework-path <path>   Point Cargo.toml at a local laravel-wasi/rust-framework checkout
  --force                   Overwrite files if the target directory already exists
                            (an existing .env, and its APP_KEY, is kept)
  -h, --help                Show this help";

/// Frontend stack scaffolded by `laravel-wasi new --frontend=<stack>`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Frontend {
    #[default]
    InertiaReact,
    InertiaVue,
    InertiaSvelte,
    Topcoat,
}

impl Frontend {
    /// Canonical CLI flag value for this frontend stack.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InertiaReact => "inertia-react",
            Self::InertiaVue => "inertia-vue",
            Self::InertiaSvelte => "inertia-svelte",
            Self::Topcoat => "topcoat",
        }
    }
}

impl fmt::Display for Frontend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Frontend {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim().to_ascii_lowercase().as_str() {
            "inertia-react" | "react" => Ok(Self::InertiaReact),
            "inertia-vue" | "vue" => Ok(Self::InertiaVue),
            "inertia-svelte" | "svelte" => Ok(Self::InertiaSvelte),
            "topcoat" => Ok(Self::Topcoat),
            other => Err(format!(
                "unknown frontend `{other}` (expected one of: inertia-react, inertia-vue, inertia-svelte, topcoat)"
            )),
        }
    }
}

/// Options for scaffolding a new project.
#[derive(Debug, Clone)]
pub struct NewOptions {
    pub name: String,
    pub parent_dir: PathBuf,
    pub framework_path: Option<PathBuf>,
    pub frontend: Frontend,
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
    let mut frontend = Frontend::default();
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
        if let Some(value) = arg.strip_prefix("--frontend=") {
            frontend = value.parse()?;
        } else {
            match arg.as_str() {
                "--frontend" => frontend = next(&mut i, "--frontend")?.parse()?,
                "--path" => parent_dir = PathBuf::from(next(&mut i, "--path")?),
                "--framework-path" => {
                    framework_path = Some(PathBuf::from(next(&mut i, "--framework-path")?))
                }
                "--force" => force = true,
                flag if flag.starts_with('-') => return Err(format!("unknown option `{flag}`")),
                positional if name.is_none() => name = Some(positional.to_owned()),
                extra => return Err(format!("unexpected argument `{extra}`")),
            }
        }
        i += 1;
    }

    let name = name.ok_or_else(|| format!("missing project name\n\n{USAGE}"))?;
    let kept_dotenv = parent_dir.join(&name).join(".env").exists();
    let dir = scaffold(&NewOptions {
        name,
        parent_dir,
        framework_path,
        frontend,
        force,
    })?;

    println!(
        "Created Laravel-WASI ({frontend}) application in {}",
        dir.display()
    );
    if kept_dotenv {
        println!(
            "Kept the existing {} and its APP_KEY, so what it encrypted stays readable",
            dir.join(".env").display()
        );
    }
    println!();
    println!("Next steps:");
    println!("  cd {}", dir.display());
    if frontend != Frontend::Topcoat {
        println!("  npm install && npm run build");
    }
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

    let files: Vec<(&str, String)> = match opts.frontend {
        Frontend::Topcoat => topcoat_files(
            &bin_name,
            &app_key,
            &framework_dep,
            opts.framework_path.as_deref(),
        ),
        inertia_frontend => inertia_files(&bin_name, &app_key, &framework_dep, inertia_frontend),
    };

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

fn topcoat_bridge_dep(framework_path: Option<&Path>) -> String {
    if let Some(fw) = framework_path
        && let Some(repo_root) = fw.parent()
    {
        let local_bridge = repo_root.join("crates/topcoat");
        if local_bridge.join("Cargo.toml").is_file() {
            let escaped = local_bridge
                .display()
                .to_string()
                .replace('\\', "\\\\")
                .replace('"', "\\\"");
            return format!("path = \"{escaped}\"");
        }
    }
    "git = \"https://github.com/laravel-wasi/laravel-wasi\"".to_owned()
}

fn topcoat_files(
    bin_name: &str,
    app_key: &str,
    framework_dep: &str,
    framework_path: Option<&Path>,
) -> Vec<(&'static str, String)> {
    let bridge_dep = topcoat_bridge_dep(framework_path);
    vec![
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
                 laravel = {{ package = \"laravel-rust\", {framework_dep}, default-features = false }}\n\
                 laravel-wasi-topcoat = {{ {bridge_dep} }}\n\
                 topcoat = {{ version = \"0.12.1\", default-features = false, features = [\"asset\", \"discover\", \"router\", \"runtime\", \"tower\", \"view\"] }}\n\
                 serde = {{ version = \"1\", features = [\"derive\"] }}\n\
                 serde_json = \"1\"\n\n\
                 [target.'cfg(not(target_arch = \"wasm32\"))'.dependencies]\n\
                 laravel = {{ package = \"laravel-rust\", {framework_dep}, features = [\"database-sqlite\"] }}\n\n\
                 [target.'cfg(target_os = \"wasi\")'.dependencies]\n\
                 laravel = {{ package = \"laravel-rust\", {framework_dep}, default-features = false, features = [\"runtime-wasi\", \"database-wasi\"] }}\n\n\
                 [target.'cfg(all(target_arch = \"wasm32\", target_os = \"unknown\"))'.dependencies]\n\
                 laravel = {{ package = \"laravel-rust\", {framework_dep}, default-features = false, features = [\"runtime-workers\", \"database-wasi\"] }}\n\n\
                 [workspace]\n"
            ),
        ),
        (
            "laravel.toml",
            format!(
                "[app]\n\
                 name = \"{bin_name}\"\n\
                 component = \"target/wasm32-wasip2/release/{bin_name}.wasm\"\n\
                 assets_dir = \"public/_topcoat/assets\"\n\n\
                 [build]\n\
                 default_target = \"wasi\"\n\
                 profile = \"release\"\n\
                 watch = [\"src\", \"public/_topcoat\", \"Cargo.toml\", \"laravel.toml\"]\n\n\
                 [variables]\n\
                 APP_NAME = \"{bin_name}\"\n\
                 # Safe when unset, as on a deployment; `.env` sets them for development.\n\
                 APP_ENV = {{ env = \"APP_ENV\", default = \"production\" }}\n\
                 APP_DEBUG = {{ env = \"APP_DEBUG\", default = \"false\" }}\n\
                 APP_KEY = {{ env = \"APP_KEY\", secret = true }}\n\
                 SESSION_DRIVER = {{ env = \"SESSION_DRIVER\", default = \"cookie\" }}\n\n\
                 [limits]\n\
                 max_memory_mb = 256\n\
                 request_timeout_ms = 30000\n"
            ),
        ),
        (
            ".env",
            format!("APP_KEY={app_key}\nAPP_ENV=local\nAPP_DEBUG=true\nSESSION_DRIVER=cookie\n"),
        ),
        (
            ".env.example",
            "APP_KEY=\nAPP_ENV=local\nAPP_DEBUG=true\nSESSION_DRIVER=cookie\n".to_owned(),
        ),
        (".gitignore", "/target\n/.laravel\n.env\n".to_owned()),
        (
            "src/main.rs",
            "laravel::main!(app::app::configure());\n".to_owned(),
        ),
        (
            "src/lib.rs",
            "pub mod app;\n\
             pub mod console;\n\
             pub mod models;\n\
             pub mod routes;\n\
             pub mod web;\n"
                .to_owned(),
        ),
        (
            "src/app.rs",
            "use laravel::Application;\n\
             use laravel::foundation::ApplicationBuilder;\n\n\
             use crate::{routes, web};\n\n\
             pub fn configure() -> ApplicationBuilder {\n\
             \x20   laravel_wasi_topcoat::install_once(web::router);\n\n\
             \x20   Application::configure().with_routing(|routing, _| {\n\
             \x20       routing\n\
             \x20           .health(\"/up\")\n\
             \x20           .api(routes::api::routes)\n\
             \x20           .web(|route| {\n\
             \x20               route.get(\n\
             \x20                   laravel_wasi_topcoat::RUNTIME_SCRIPT_PATH,\n\
             \x20                   laravel_wasi_topcoat::runtime_script,\n\
             \x20               );\n\
             \x20               route.fallback(laravel_wasi_topcoat::fallback);\n\
             \x20           });\n\
             \x20   })\n\
             }\n"
            .to_owned(),
        ),
        ("src/routes/mod.rs", "pub mod api;\n".to_owned()),
        (
            "src/routes/api.rs",
            "use laravel::routing::Router;\n\n\
             pub fn routes(route: &mut Router) {\n\
             \x20   route.get(\"/health\", || async { \"ok\" });\n\
             }\n"
            .to_owned(),
        ),
        (
            "src/web/mod.rs",
            format!(
                "use laravel_wasi_topcoat::{{DEFAULT_ASSET_BASE_URL, runtime_assets}};\n\
                 use topcoat::{{\n\
                 \x20   Result,\n\
                 \x20   asset::RouterBuilderAssetExt as _,\n\
                 \x20   context::Cx,\n\
                 \x20   router::{{Router, RouterBuilderDiscoverExt as _, Slot, layout, module_router, page}},\n\
                 \x20   runtime::{{Event, RuntimeLayer, Signal, procedure, shard, signal}},\n\
                 \x20   view::{{View, view}},\n\
                 }};\n\n\
                 pub fn router() -> Router {{\n\
                 \x20   module_router!()\n\
                 \x20       .discover()\n\
                 \x20       .assets(runtime_assets(DEFAULT_ASSET_BASE_URL))\n\
                 \x20       .layer(RuntimeLayer::new())\n\
                 \x20       .build()\n\
                 }}\n\n\
                 #[layout]\n\
                 async fn root(cx: &Cx, slot: Slot<'_>) -> Result<impl View> {{\n\
                 \x20   let _ = cx;\n\
                 \x20   Ok(view! {{\n\
                 \x20       <!DOCTYPE html>\n\
                 \x20       <html lang=\"en\">\n\
                 \x20           <head>\n\
                 \x20               <meta charset=\"utf-8\">\n\
                 \x20               <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
                 \x20               <title>\"{bin_name}\"</title>\n\
                 \x20               <script type=\"module\" src=(topcoat::runtime::SCRIPT)></script>\n\
                 \x20           </head>\n\
                 \x20           <body>(slot)</body>\n\
                 \x20       </html>\n\
                 \x20   }})\n\
                 }}\n\n\
                 #[page]\n\
                 async fn home(cx: &Cx) -> Result<impl View> {{\n\
                 \x20   let count = signal(cx, || 0u32);\n\
                 \x20   Ok(view! {{\n\
                 \x20       <main>\n\
                 \x20           <h1>\"{bin_name}\"</h1>\n\
                 \x20           <p>\"Laravel-WASI backend + Topcoat Rust SSR frontend.\"</p>\n\
                 \x20           counter(count: count)\n\
                 \x20       </main>\n\
                 \x20   }})\n\
                 }}\n\n\
                 #[shard]\n\
                 async fn counter(cx: &Cx, count: Signal<u32>) -> Result<impl View> {{\n\
                 \x20   let _ = cx;\n\
                 \x20   let current = count.get();\n\
                 \x20   Ok(view! {{\n\
                 \x20       <section>\n\
                 \x20           <span>\"Count: \" (current)</span>\n\
                 \x20           <button @click=$(async |_e: Event| {{\n\
                 \x20               let next = increment(count.get()).await;\n\
                 \x20               count.set(next);\n\
                 \x20           }})>\"Increment\"</button>\n\
                 \x20       </section>\n\
                 \x20   }})\n\
                 }}\n\n\
                 #[procedure]\n\
                 async fn increment(cx: &Cx, value: u32) -> Result<u32> {{\n\
                 \x20   let _ = cx;\n\
                 \x20   Ok(value + 1)\n\
                 }}\n"
            ),
        ),
        (
            "src/models/mod.rs",
            "// Add models here, e.g. `laravel-wasi make:model Post --migration --factory`.\n"
                .to_owned(),
        ),
        ("src/console/mod.rs", "pub mod inspire;\n".to_owned()),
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
            "public/_topcoat/assets/manifest.toml",
            "version = 1\nassets = []\n".to_owned(),
        ),
    ]
}

fn inertia_files(
    bin_name: &str,
    app_key: &str,
    framework_dep: &str,
    frontend: Frontend,
) -> Vec<(&'static str, String)> {
    let (entry_rel, package_json, entry_src, welcome_rel, welcome_src) = match frontend {
        Frontend::InertiaVue => (
            "resources/js/app.ts",
            format!(
                "{{\n\
                 \x20 \"name\": \"{bin_name}\",\n\
                 \x20 \"private\": true,\n\
                 \x20 \"type\": \"module\",\n\
                 \x20 \"scripts\": {{\n\
                 \x20   \"dev\": \"vite\",\n\
                 \x20   \"build\": \"vite build\"\n\
                 \x20 }},\n\
                 \x20 \"dependencies\": {{\n\
                 \x20   \"@inertiajs/vue3\": \"^2.0.0\",\n\
                 \x20   \"vue\": \"^3.5.0\"\n\
                 \x20 }},\n\
                 \x20 \"devDependencies\": {{\n\
                 \x20   \"@vitejs/plugin-vue\": \"^5.2.0\",\n\
                 \x20   \"vite\": \"^6.0.0\"\n\
                 \x20 }}\n\
                 }}\n"
            ),
            "import { createApp, h } from 'vue';\n\
             import { createInertiaApp } from '@inertiajs/vue3';\n\n\
             createInertiaApp({\n\
             \x20 resolve: (name) => {\n\
             \x20   const pages = import.meta.glob('./Pages/**/*.vue', { eager: true });\n\
             \x20   return pages[`./Pages/${name}.vue`];\n\
             \x20 },\n\
             \x20 setup({ el, App, props, plugin }) {\n\
             \x20   createApp({ render: () => h(App, props) }).use(plugin).mount(el);\n\
             \x20 },\n\
             });\n"
                .to_owned(),
            "resources/js/Pages/Welcome.vue",
            "<script setup lang=\"ts\">\n\
             defineProps<{ laravelVersion: string }>();\n\
             </script>\n\n\
             <template>\n\
             \x20 <main>\n\
             \x20   <h1>Laravel-WASI + Inertia Vue</h1>\n\
             \x20   <p>Version: {{ laravelVersion }}</p>\n\
             \x20 </main>\n\
             </template>\n"
                .to_owned(),
        ),
        Frontend::InertiaSvelte => (
            "resources/js/app.ts",
            format!(
                "{{\n\
                 \x20 \"name\": \"{bin_name}\",\n\
                 \x20 \"private\": true,\n\
                 \x20 \"type\": \"module\",\n\
                 \x20 \"scripts\": {{\n\
                 \x20   \"dev\": \"vite\",\n\
                 \x20   \"build\": \"vite build\"\n\
                 \x20 }},\n\
                 \x20 \"dependencies\": {{\n\
                 \x20   \"@inertiajs/svelte\": \"^2.0.0\",\n\
                 \x20   \"svelte\": \"^5.0.0\"\n\
                 \x20 }},\n\
                 \x20 \"devDependencies\": {{\n\
                 \x20   \"@sveltejs/vite-plugin-svelte\": \"^5.0.0\",\n\
                 \x20   \"vite\": \"^6.0.0\"\n\
                 \x20 }}\n\
                 }}\n"
            ),
            "import { createInertiaApp } from '@inertiajs/svelte';\n\
             import { mount } from 'svelte';\n\n\
             createInertiaApp({\n\
             \x20 resolve: (name) => {\n\
             \x20   const pages = import.meta.glob('./Pages/**/*.svelte', { eager: true });\n\
             \x20   return pages[`./Pages/${name}.svelte`];\n\
             \x20 },\n\
             \x20 setup({ el, App, props }) {\n\
             \x20   mount(App, { target: el, props });\n\
             \x20 },\n\
             });\n"
                .to_owned(),
            "resources/js/Pages/Welcome.svelte",
            "<script lang=\"ts\">\n\
             \x20 let { laravelVersion }: { laravelVersion: string } = $props();\n\
             </script>\n\n\
             <main>\n\
             \x20 <h1>Laravel-WASI + Inertia Svelte</h1>\n\
             \x20 <p>Version: {laravelVersion}</p>\n\
             </main>\n"
                .to_owned(),
        ),
        Frontend::InertiaReact | Frontend::Topcoat => (
            "resources/js/app.tsx",
            format!(
                "{{\n\
                 \x20 \"name\": \"{bin_name}\",\n\
                 \x20 \"private\": true,\n\
                 \x20 \"type\": \"module\",\n\
                 \x20 \"scripts\": {{\n\
                 \x20   \"dev\": \"vite\",\n\
                 \x20   \"build\": \"vite build\"\n\
                 \x20 }},\n\
                 \x20 \"dependencies\": {{\n\
                 \x20   \"@inertiajs/react\": \"^2.0.0\",\n\
                 \x20   \"react\": \"^19.0.0\",\n\
                 \x20   \"react-dom\": \"^19.0.0\"\n\
                 \x20 }},\n\
                 \x20 \"devDependencies\": {{\n\
                 \x20   \"@vitejs/plugin-react\": \"^4.3.0\",\n\
                 \x20   \"vite\": \"^6.0.0\"\n\
                 \x20 }}\n\
                 }}\n"
            ),
            "import { createRoot } from 'react-dom/client';\n\
             import { createInertiaApp } from '@inertiajs/react';\n\n\
             createInertiaApp({\n\
             \x20 resolve: (name) => {\n\
             \x20   const pages = import.meta.glob('./Pages/**/*.tsx', { eager: true });\n\
             \x20   return pages[`./Pages/${name}.tsx`];\n\
             \x20 },\n\
             \x20 setup({ el, App, props }) {\n\
             \x20   createRoot(el).render(<App {...props} />);\n\
             \x20 },\n\
             });\n"
                .to_owned(),
            "resources/js/Pages/Welcome.tsx",
            "export default function Welcome({ laravelVersion }: { laravelVersion: string }) {\n\
             \x20 return (\n\
             \x20   <main>\n\
             \x20     <h1>Laravel-WASI + Inertia React</h1>\n\
             \x20     <p>Version: {laravelVersion}</p>\n\
             \x20   </main>\n\
             \x20 );\n\
             }\n"
            .to_owned(),
        ),
    };

    let vite_config = match frontend {
        Frontend::InertiaVue => format!(
            "import vue from '@vitejs/plugin-vue';\n\
             import {{ defineConfig }} from 'vite';\n\n\
             export default defineConfig({{\n\
             \x20   plugins: [vue()],\n\
             \x20   build: {{\n\
             \x20       outDir: 'public/build',\n\
             \x20       manifest: 'manifest.json',\n\
             \x20       rollupOptions: {{\n\
             \x20           input: '{entry_rel}',\n\
             \x20       }},\n\
             \x20   }},\n\
             }});\n"
        ),
        Frontend::InertiaSvelte => format!(
            "import {{ svelte }} from '@sveltejs/vite-plugin-svelte';\n\
             import {{ defineConfig }} from 'vite';\n\n\
             export default defineConfig({{\n\
             \x20   plugins: [svelte()],\n\
             \x20   build: {{\n\
             \x20       outDir: 'public/build',\n\
             \x20       manifest: 'manifest.json',\n\
             \x20       rollupOptions: {{\n\
             \x20           input: '{entry_rel}',\n\
             \x20       }},\n\
             \x20   }},\n\
             }});\n"
        ),
        Frontend::InertiaReact | Frontend::Topcoat => format!(
            "import react from '@vitejs/plugin-react';\n\
             import {{ defineConfig }} from 'vite';\n\n\
             export default defineConfig({{\n\
             \x20   plugins: [react()],\n\
             \x20   build: {{\n\
             \x20       outDir: 'public/build',\n\
             \x20       manifest: 'manifest.json',\n\
             \x20       rollupOptions: {{\n\
             \x20           input: '{entry_rel}',\n\
             \x20       }},\n\
             \x20   }},\n\
             }});\n"
        ),
    };

    vec![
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
        ("package.json", package_json),
        ("vite.config.ts", vite_config),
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
        ("src/console/mod.rs", "pub mod inspire;\n".to_owned()),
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
            format!(
                "<!DOCTYPE html>\n\
                 <html lang=\"en\">\n\
                 <head>\n\
                 \x20   <meta charset=\"utf-8\">\n\
                 \x20   <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
                 \x20   <title>{{{{ page.props.name }}}}</title>\n\
                 \x20   {{{{ vite(\"{entry_rel}\") }}}}\n\
                 \x20   {{{{ inertia_head }}}}\n\
                 </head>\n\
                 <body>\n\
                 \x20   {{{{ inertia }}}}\n\
                 </body>\n\
                 </html>\n"
            ),
        ),
        (entry_rel, entry_src),
        (welcome_rel, welcome_src),
        (
            "public/build/manifest.json",
            format!(
                "{{\n\
                 \x20 \"{entry_rel}\": {{\n\
                 \x20   \"file\": \"assets/app.js\",\n\
                 \x20   \"src\": \"{entry_rel}\",\n\
                 \x20   \"isEntry\": true\n\
                 \x20 }}\n\
                 }}\n"
            ),
        ),
        (
            "public/build/assets/app.js",
            "// Frontend bundle placeholder (replace with Vite build output).\n".to_owned(),
        ),
    ]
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

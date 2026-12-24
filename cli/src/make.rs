//! `make:*` file-template generators (moved from E6 to E5 per PLAN.md §4.2).
//!
//! Supported generators:
//! - `make:model <Name> [--migration] [--factory] [--policy]`
//! - `make:handler <Name> [--resource]`
//! - `make:migration <name> [--create <table>]`
//! - `make:job <Name>`
//! - `make:middleware <Name>`
//! - `make:policy <Name> [--model <Model>]`
//! - `make:command <Name> [--signature <sig>]`

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const USAGE: &str = "\
Usage: laravel-wasi make:<kind> <Name> [options]

Kinds:
  make:model <Name>       Create src/models/<name>.rs
    --migration           Also create a create_<table>_table migration
    --factory             Include a #[factory(<Name>)] struct
    --policy              Include a policy for the model, which denies everything until you fill it in
  make:handler <Name>     Create src/http/handlers/<name>.rs
    --resource            Include index, show, store, update, destroy handlers
  make:migration <name>   Create database/migrations/<timestamp>_<name>.rs
    --create <table>      Emit a tx.schema().create(<table>, ...) stub
  make:job <Name>         Create src/jobs/<name>.rs
  make:middleware <Name>  Create src/http/middleware/<name>.rs
  make:policy <Name>      Create src/policies/<name>.rs, which denies everything until you fill it in
    --model <Model>       The model it is for [default: the one named like the policy, if it exists]
                          Policies need a User model that derives Authenticatable
  make:command <Name>     Create src/console/<name>.rs
    --signature <sig>     Command signature (default: app:<kebab-name>)

Common options:
  --path <dir>            Project root directory [default: .]
  --force                 Overwrite existing files
  -h, --help              Show this help";

/// The model of the application's users, whom policies check.
const USER: &str = "User";

/// Rust's keywords, those it reserves for later included.
const KEYWORDS: [&str; 51] = [
    "abstract", "as", "async", "await", "become", "box", "break", "const", "continue", "crate",
    "do", "dyn", "else", "enum", "extern", "false", "final", "fn", "for", "gen", "if", "impl",
    "in", "let", "loop", "macro", "match", "mod", "move", "mut", "override", "priv", "pub", "ref",
    "return", "self", "static", "struct", "super", "trait", "true", "try", "type", "typeof",
    "unsafe", "unsized", "use", "virtual", "where", "while", "yield",
];

/// Dispatches a `make:*` subcommand.
pub fn run(command: &str, args: &[String]) -> Result<(), String> {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{USAGE}");
        return Ok(());
    }

    let mut name: Option<String> = None;
    let mut root = PathBuf::from(".");
    let mut force = false;
    let mut with_migration = false;
    let mut with_factory = false;
    let mut with_policy = false;
    let mut resource = false;
    let mut create_table: Option<String> = None;
    let mut model_name: Option<String> = None;
    let mut signature: Option<String> = None;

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
            "--path" => root = PathBuf::from(next(&mut i, "--path")?),
            "--force" => force = true,
            "--migration" | "-m" => with_migration = true,
            "--factory" | "-f" => with_factory = true,
            "--policy" | "-p" => with_policy = true,
            "--resource" | "-r" => resource = true,
            "--create" => create_table = Some(next(&mut i, "--create")?),
            "--model" => model_name = Some(next(&mut i, "--model")?),
            "--signature" => signature = Some(next(&mut i, "--signature")?),
            flag if flag.starts_with('-') => {
                return Err(format!("unknown option `{flag}` for `{command}`"));
            }
            positional if name.is_none() => name = Some(positional.to_owned()),
            extra => return Err(format!("unexpected argument `{extra}` for `{command}`")),
        }
        i += 1;
    }

    let raw_name = name.ok_or_else(|| format!("`{command}` requires a name\n\n{USAGE}"))?;
    let has_policy = command == "make:policy" || (command == "make:model" && with_policy);
    let created = match command {
        "make:model" => make_model(
            &root,
            &raw_name,
            with_migration,
            with_factory,
            with_policy,
            force,
        )?,
        "make:handler" => vec![make_handler(&root, &raw_name, resource, force)?],
        "make:migration" => vec![make_migration(
            &root,
            &raw_name,
            create_table.as_deref(),
            force,
        )?],
        "make:job" => vec![make_job(&root, &raw_name, force)?],
        "make:middleware" => vec![make_middleware(&root, &raw_name, force)?],
        "make:policy" => vec![make_policy(&root, &raw_name, model_name.as_deref(), force)?],
        "make:command" => vec![make_command(&root, &raw_name, signature.as_deref(), force)?],
        other => return Err(format!("unknown generator `{other}`\n\n{USAGE}")),
    };

    for path in created {
        println!("created {}", path.display());
    }
    if has_policy && !has_authenticatable_user(&root) {
        eprintln!(
            "note: a policy checks the application's users, so it doesn't compile without a `{USER}` \
             model that derives `laravel::auth::Authenticatable`, exported from src/models/mod.rs"
        );
    }
    Ok(())
}

fn has_authenticatable_user(root: &Path) -> bool {
    let file = format!("{}.rs", to_snake_case(USER));
    fs::read_to_string(root.join("src/models").join(file))
        .is_ok_and(|model| code(&model).any(|line| line.contains("Authenticatable")))
        && models_export(root, USER)
}

fn make_model(
    root: &Path,
    raw_name: &str,
    with_migration: bool,
    with_factory: bool,
    with_policy: bool,
    force: bool,
) -> Result<Vec<PathBuf>, String> {
    let type_name = to_pascal_case(raw_name)?;
    let module_name = to_snake_case(&type_name);
    let mut out = Vec::new();

    let mut content = String::new();
    if with_policy {
        content.push_str("use laravel::auth::policy;\n");
    }
    if with_factory {
        content.push_str("use laravel::model::{Faker, IntoCreate, create, factory, model};\n");
    } else {
        content.push_str("use laravel::model::model;\n");
    }
    content.push_str("use laravel::time::Timestamp;\n\n");
    if with_policy && type_name != USER {
        content.push_str(&format!("use crate::models::{USER};\n\n"));
    }
    content.push_str(&format!(
        "#[model]\n\
         pub struct {type_name} {{\n\
         \x20   pub id: i64,\n\
         \x20   pub created_at: Timestamp,\n\
         \x20   pub updated_at: Timestamp,\n\
         }}\n"
    ));

    if with_factory {
        content.push_str(&format!(
            "\n#[factory({type_name})]\n\
             pub struct {type_name}Factory;\n\n\
             impl {type_name}Factory {{\n\
             \x20   fn definition(_fake: &mut Faker) -> impl IntoCreate<{type_name}> {{\n\
             \x20       create!({type_name} {{}})\n\
             \x20   }}\n\
             }}\n"
        ));
    }

    if with_policy {
        content.push('\n');
        content.push_str(&policy(&format!("{type_name}Policy"), Some(&type_name)));
    }

    let model_path = root.join("src/models").join(format!("{module_name}.rs"));
    write_file(&model_path, &content, force)?;
    out.push(model_path);

    if with_migration {
        let table = model_table_name(&type_name);
        let mig = make_migration(root, &format!("create_{table}_table"), Some(&table), force)?;
        out.push(mig);
    }

    Ok(out)
}

fn make_handler(
    root: &Path,
    raw_name: &str,
    resource: bool,
    force: bool,
) -> Result<PathBuf, String> {
    let pascal = to_pascal_case(raw_name)?;
    let module_name = to_snake_case(&pascal);
    let content = if resource {
        format!(
            "use laravel::http::StatusCode;\n\
             use laravel::prelude::*;\n\n\
             pub async fn index() -> impl IntoResponse {{\n\
             \x20   StatusCode::OK\n\
             }}\n\n\
             pub async fn show(Params(id): Params<i64>) -> impl IntoResponse {{\n\
             \x20   format!(\"{module_name} #{{id}}\")\n\
             }}\n\n\
             pub async fn store() -> impl IntoResponse {{\n\
             \x20   StatusCode::CREATED\n\
             }}\n\n\
             pub async fn update(Params(id): Params<i64>) -> impl IntoResponse {{\n\
             \x20   format!(\"updated {module_name} #{{id}}\")\n\
             }}\n\n\
             pub async fn destroy(Params(_id): Params<i64>) -> impl IntoResponse {{\n\
             \x20   StatusCode::NO_CONTENT\n\
             }}\n"
        )
    } else {
        format!(
            "use laravel::prelude::*;\n\n\
             pub async fn show() -> impl IntoResponse {{\n\
             \x20   \"{module_name}\"\n\
             }}\n"
        )
    };

    let path = root
        .join("src/http/handlers")
        .join(format!("{module_name}.rs"));
    write_file(&path, &content, force)?;
    Ok(path)
}

fn make_migration(
    root: &Path,
    raw_name: &str,
    create_table: Option<&str>,
    force: bool,
) -> Result<PathBuf, String> {
    let snake = to_snake_case(raw_name);
    if snake.is_empty() {
        return Err("migration name must contain at least one letter or digit".into());
    }
    if let Some(table) = create_table {
        validate_table_name(table)?;
    }
    let table = create_table.map(ToOwned::to_owned).or_else(|| {
        snake
            .strip_prefix("create_")
            .and_then(|s| s.strip_suffix("_table"))
            .map(ToOwned::to_owned)
    });

    let body = match table {
        Some(table) => format!(
            "    tx.schema()\n\
             \x20       .create(\"{table}\", |table| {{\n\
             \x20           table.id();\n\
             \x20           table.timestamps();\n\
             \x20       }})\n\
             \x20       .await\n"
        ),
        None => "    let _ = tx;\n    Ok(())\n".into(),
    };

    let content = format!(
        "use laravel::db::Transaction;\n\n\
         pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {{\n\
         {body}}}\n"
    );

    let stamp = migration_timestamp();
    let path = root
        .join("database/migrations")
        .join(format!("{stamp}_{snake}.rs"));
    write_file(&path, &content, force)?;
    Ok(path)
}

fn make_job(root: &Path, raw_name: &str, force: bool) -> Result<PathBuf, String> {
    let type_name = to_pascal_case(raw_name)?;
    if type_name == "Queueable" {
        return Err("`Queueable` is what a job derives, so it can't be a job's name".into());
    }
    let module_name = to_snake_case(&type_name);
    let content = format!(
        "use laravel::queue::{{Queueable, job}};\n\n\
         #[derive(Queueable)]\n\
         pub struct {type_name};\n\n\
         #[job]\n\
         impl {type_name} {{\n\
         \x20   async fn handle(self) -> laravel::Result<()> {{\n\
         \x20       Ok(())\n\
         \x20   }}\n\
         }}\n"
    );
    let path = root.join("src/jobs").join(format!("{module_name}.rs"));
    write_file(&path, &content, force)?;
    Ok(path)
}

fn make_middleware(root: &Path, raw_name: &str, force: bool) -> Result<PathBuf, String> {
    let fn_name = function_name(raw_name)?;
    let content = format!(
        "use laravel::http::{{Next, Request, Response, middleware}};\n\n\
         #[middleware]\n\
         pub async fn {fn_name}(request: Request, next: Next) -> Response {{\n\
         \x20   next.run(request).await\n\
         }}\n"
    );
    let path = root
        .join("src/http/middleware")
        .join(format!("{fn_name}.rs"));
    write_file(&path, &content, force)?;
    Ok(path)
}

fn make_policy(
    root: &Path,
    raw_name: &str,
    model_name: Option<&str>,
    force: bool,
) -> Result<PathBuf, String> {
    let mut type_name = to_pascal_case(raw_name)?;
    if !type_name.ends_with("Policy") {
        type_name.push_str("Policy");
    }
    let module_name = to_snake_case(&type_name);
    let model = match model_name {
        Some(name) => Some(to_pascal_case(name)?),
        None => type_name
            .strip_suffix("Policy")
            .filter(|name| {
                let file = format!("{}.rs", to_snake_case(name));
                root.join("src/models").join(file).is_file()
            })
            .map(ToOwned::to_owned),
    };
    let mut imports = vec![USER];
    imports.extend(model.as_deref().filter(|name| *name != USER));
    imports.sort_unstable();
    let imports = match imports.as_slice() {
        [one] => (*one).to_owned(),
        several => format!("{{{}}}", several.join(", ")),
    };
    let content = format!(
        "use laravel::auth::policy;\n\n\
         use crate::models::{imports};\n\n\
         {}",
        policy(&type_name, model.as_deref())
    );
    let path = root.join("src/policies").join(format!("{module_name}.rs"));
    write_file(&path, &content, force)?;

    if let Some(model) = model.filter(|name| name != USER && !models_export(root, name)) {
        eprintln!(
            "note: the policy imports `crate::models::{model}`, so it doesn't compile until \
             src/models/mod.rs exports that model"
        );
    }
    Ok(path)
}

/// Whether the application seems to have `crate::models::{name}`.
fn models_export(root: &Path, name: &str) -> bool {
    fs::read_to_string(root.join("src/models/mod.rs"))
        .or_else(|_| fs::read_to_string(root.join("src/models.rs")))
        .is_ok_and(|models| exports(&models, name))
}

/// Whether the source of a module seems to define or export `name`.
fn exports(module: &str, name: &str) -> bool {
    let glob = format!("{}::*", to_snake_case(name));
    code(module).any(|line| {
        line.contains(&glob)
            || line
                .split(|c: char| !c.is_alphanumeric() && c != '_')
                .any(|word| word == name)
    })
}

/// The lines of `source` without their `//` comments.
fn code(source: &str) -> impl Iterator<Item = &str> {
    source
        .lines()
        .map(|line| line.split("//").next().unwrap_or_default())
}

/// A policy struct and the abilities of the usual actions, on `model` when it is for one. They deny
/// everything, so forgetting to fill one in never lets anyone through.
fn policy(type_name: &str, model: Option<&str>) -> String {
    let record = model.map(|name| {
        let mut argument = to_snake_case(name);
        // A policy for users takes two of them: the one who acts, and the one acted on.
        if argument == "user" {
            argument = "model".to_owned();
        }
        format!(", _{argument}: &{name}")
    });
    let abilities: Vec<String> = [
        ("view_any", Some("")),
        ("view", record.as_deref()),
        ("create", Some("")),
        ("update", record.as_deref()),
        ("delete", record.as_deref()),
    ]
    .into_iter()
    .filter_map(|(ability, record)| {
        Some(format!(
            "\x20   pub fn {ability}(_user: &{USER}{}) -> bool {{\n\
             \x20       false\n\
             \x20   }}\n",
            record?
        ))
    })
    .collect();
    format!(
        "pub struct {type_name};\n\n\
         #[policy]\n\
         impl {type_name} {{\n\
         {}\
         }}\n",
        abilities.join("\n")
    )
}

fn make_command(
    root: &Path,
    raw_name: &str,
    signature: Option<&str>,
    force: bool,
) -> Result<PathBuf, String> {
    let fn_name = function_name(raw_name)?;
    let sig = match signature {
        Some(s) => {
            validate_signature(s)?;
            s.to_owned()
        }
        None => format!("app:{}", fn_name.replace('_', "-")),
    };
    let content = format!(
        "use laravel::console::{{Console, command}};\n\n\
         #[command(\"{sig}\")]\n\
         pub async fn {fn_name}(console: &mut Console) {{\n\
         \x20   console.info(\"Running {sig}\");\n\
         }}\n"
    );
    let path = root.join("src/console").join(format!("{fn_name}.rs"));
    write_file(&path, &content, force)?;
    Ok(path)
}

/// The generated migration writes the name into a string literal, so it must be an identifier.
fn validate_table_name(table: &str) -> Result<(), String> {
    let mut chars = table.chars();
    let valid = chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    if valid {
        Ok(())
    } else {
        Err(format!(
            "`{table}` is not a table name: use ASCII letters, digits, and `_`, not starting with a digit"
        ))
    }
}

/// A command name as typed after `laravel-wasi console --`: `:`-separated words of ASCII letters,
/// digits, `-`, and `_`, such as `stats:sync`.
fn validate_signature(signature: &str) -> Result<(), String> {
    let valid = !signature.starts_with('-')
        && signature.split(':').all(|word| {
            !word.is_empty()
                && word
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        });
    if valid {
        Ok(())
    } else {
        Err(format!(
            "`{signature}` is not a command name: use `:`-separated words of ASCII letters, digits, `-`, and `_`, such as `stats:sync`"
        ))
    }
}

fn write_file(path: &Path, content: &str, force: bool) -> Result<(), String> {
    if path.exists() && !force {
        return Err(format!(
            "`{}` already exists (pass `--force` to overwrite)",
            path.display()
        ));
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("couldn't create `{}`: {e}", parent.display()))?;
    }
    fs::write(path, content).map_err(|e| format!("couldn't write `{}`: {e}", path.display()))
}

fn to_pascal_case(input: &str) -> Result<String, String> {
    let mut out = String::new();
    let mut upper = true;
    for ch in input.chars() {
        if ch == '_' || ch == '-' || ch == ' ' || ch == '/' {
            upper = true;
            continue;
        }
        if !ch.is_ascii_alphanumeric() {
            return Err(format!("`{input}` contains unsupported character `{ch}`"));
        }
        if upper {
            out.push(ch.to_ascii_uppercase());
            upper = false;
        } else {
            out.push(ch);
        }
    }
    if out.is_empty() || out.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        return Err(format!("`{input}` is not a valid Rust identifier"));
    }
    // Other keywords can name a module as `r#match`, which these can't.
    if ["Crate", "Self", "Super"].contains(&out.as_str()) {
        return Err(format!(
            "`{input}` is a Rust keyword that can't name a module"
        ));
    }
    Ok(out)
}

/// The name of a generated function, which is also its file's.
fn function_name(raw_name: &str) -> Result<String, String> {
    let name = to_snake_case(&to_pascal_case(raw_name)?);
    if KEYWORDS.contains(&name.as_str()) {
        return Err(format!(
            "`{name}` is a Rust keyword, which can't be a function's name"
        ));
    }
    Ok(name)
}

fn to_snake_case(input: &str) -> String {
    let mut out = String::new();
    let mut prev_lower_or_digit = false;
    for ch in input.chars() {
        if ch == '-' || ch == ' ' || ch == '/' {
            if !out.ends_with('_') && !out.is_empty() {
                out.push('_');
            }
            prev_lower_or_digit = false;
            continue;
        }
        if ch.is_ascii_uppercase() {
            if prev_lower_or_digit && !out.ends_with('_') {
                out.push('_');
            }
            out.push(ch.to_ascii_lowercase());
            prev_lower_or_digit = false;
        } else if ch.is_ascii_alphanumeric() || ch == '_' {
            out.push(ch.to_ascii_lowercase());
            prev_lower_or_digit = ch != '_';
        }
    }
    out.trim_matches('_').to_owned()
}

/// Matches `framework/macros/model/src/model.rs` (`snake_case` + `plural`) so generated
/// migrations always create the exact table name inferred by `#[model]`.
fn model_table_name(type_name: &str) -> String {
    let mut snake = String::with_capacity(type_name.len() + 4);
    for (index, ch) in type_name.chars().enumerate() {
        if ch.is_uppercase() && index > 0 {
            snake.push('_');
        }
        snake.extend(ch.to_lowercase());
    }
    let (stem, word) = snake
        .rsplit_once('_')
        .map_or(("", snake.as_str()), |(s, w)| (s, w));
    let word = pluralizer::pluralize(word, 2, false);
    if stem.is_empty() {
        word
    } else {
        format!("{stem}_{word}")
    }
}

/// Returns a UTC timestamp formatted as `YYYY_MM_DD_HHMMSS` using Howard Hinnant's civil-from-days algorithm.
fn migration_timestamp() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;
    let sec = rem % 60;

    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };

    format!("{year:04}_{m:02}_{d:02}_{hour:02}{min:02}{sec:02}")
}

#[cfg(test)]
mod tests {
    use super::{
        exports, model_table_name, to_pascal_case, to_snake_case, validate_signature,
        validate_table_name,
    };

    #[test]
    fn values_written_into_string_literals_are_validated() {
        for table in ["posts", "blog_posts", "_audit", "v2_users"] {
            assert!(validate_table_name(table).is_ok(), "{table}");
        }
        for table in ["", "2fa", "posts\"", "a\\b", "my-table", "schema.table"] {
            assert!(validate_table_name(table).is_err(), "{table}");
        }
        for signature in ["inspire", "stats:sync", "app:sync-stats", "queue:work_2"] {
            assert!(validate_signature(signature).is_ok(), "{signature}");
        }
        for signature in [
            "",
            "-x",
            "a::b",
            "stats:",
            "say \"hi\"",
            "back\\slash",
            "two words",
        ] {
            assert!(validate_signature(signature).is_err(), "{signature}");
        }
    }

    #[test]
    fn a_models_export_is_told_from_its_module() {
        for (module, exported) in [
            ("pub mod post;\npub use post::Post;", true),
            ("pub mod post;\npub use post::{Post, PostPolicy};", true),
            ("mod post;\npub use post::*;", true),
            ("pub mod post;\npub use crate::legacy::*;", false),
            ("pub struct Post;", true),
            ("pub mod post;", false),
            ("pub mod post;\npub use post::PostPolicy;", false),
            ("pub mod post; // Post comes later", false),
            ("// Add models here, e.g. `make:model Post`.", false),
            ("", false),
        ] {
            assert_eq!(exports(module, "Post"), exported, "{module}");
        }
    }

    #[test]
    fn case_conversions() {
        assert_eq!(to_pascal_case("blog_post").unwrap(), "BlogPost");
        assert_eq!(
            to_pascal_case("SendWelcomeEmail").unwrap(),
            "SendWelcomeEmail"
        );
        assert_eq!(to_snake_case("BlogPost"), "blog_post");
        assert_eq!(to_snake_case("create-posts-table"), "create_posts_table");
        assert_eq!(model_table_name("Post"), "posts");
        assert_eq!(model_table_name("Category"), "categories");
        assert_eq!(model_table_name("Box"), "boxes");
        assert_eq!(model_table_name("Person"), "people");
        assert_eq!(model_table_name("HTTPRequest"), "h_t_t_p_requests");
    }
}

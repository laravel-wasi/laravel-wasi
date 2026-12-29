use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use laravel_wasi_cli::{build, doctor, make, new, package};
use laravel_wasi_manifest::{BuildProfile, Manifest, TargetKind};

fn temp_dir(label: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "laravel-wasi-cli-test-{label}-{}-{nanos}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn new_scaffolds_valid_manifest_and_layout() {
    let parent = temp_dir("new");
    let project = new::scaffold(&new::NewOptions {
        name: "demo-app".into(),
        parent_dir: parent.clone(),
        framework_path: Some(PathBuf::from("/tmp/framework")),
        frontend: new::Frontend::default(),
        force: false,
    })
    .unwrap();

    assert!(project.join("Cargo.toml").is_file());
    assert!(project.join("src/main.rs").is_file());
    assert!(project.join("src/app.rs").is_file());
    assert!(project.join("resources/views/app.html").is_file());
    assert!(project.join("public/build/manifest.json").is_file());

    let toml = fs::read_to_string(project.join("laravel.toml")).unwrap();
    let manifest = Manifest::from_toml_str(&toml).unwrap();
    assert_eq!(manifest.app.name, "demo-app");
    assert_eq!(manifest.build.default_target, TargetKind::Wasi);
    assert!(
        !toml.contains("base64:"),
        "APP_KEY default should live in .env, not committed laravel.toml"
    );

    let dotenv = fs::read_to_string(project.join(".env")).unwrap();
    assert!(dotenv.starts_with("APP_KEY=base64:"));
    assert!(project.join(".env.example").is_file());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::metadata(project.join(".env"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(
            mode & 0o777,
            0o600,
            ".env holds APP_KEY and is the owner's only"
        );
    }

    let cargo = fs::read_to_string(project.join("Cargo.toml")).unwrap();
    assert!(cargo.contains("path = \"/tmp/framework\""));

    // `--force` rewrites the scaffold but keeps the key, and what it encrypted.
    fs::write(project.join("Cargo.toml"), "edited").unwrap();
    new::scaffold(&new::NewOptions {
        name: "demo-app".into(),
        parent_dir: parent.clone(),
        framework_path: Some(PathBuf::from("/tmp/framework")),
        frontend: new::Frontend::default(),
        force: true,
    })
    .unwrap();
    assert_ne!(
        fs::read_to_string(project.join("Cargo.toml")).unwrap(),
        "edited"
    );
    assert_eq!(fs::read_to_string(project.join(".env")).unwrap(), dotenv);

    // Default React scaffold ships a Vite config targeting resources/js/app.tsx.
    let react_vite = fs::read_to_string(project.join("vite.config.ts")).unwrap();
    assert!(react_vite.contains("@vitejs/plugin-react"));
    assert!(react_vite.contains("resources/js/app.tsx"));
    assert!(react_vite.contains("manifest: 'manifest.json'"));

    // Verify all --frontend stacks scaffold their expected entry files and manifests.
    for (frontend, expected_file, expected_snippet) in [
        (
            new::Frontend::InertiaVue,
            "resources/js/Pages/Welcome.vue",
            "@inertiajs/vue3",
        ),
        (
            new::Frontend::InertiaSvelte,
            "resources/js/Pages/Welcome.svelte",
            "@inertiajs/svelte",
        ),
        (
            new::Frontend::Topcoat,
            "src/web/mod.rs",
            "laravel-wasi-topcoat",
        ),
    ] {
        let app_name = format!("demo-{}", frontend.as_str());
        let dir = new::scaffold(&new::NewOptions {
            name: app_name,
            parent_dir: parent.clone(),
            framework_path: Some(PathBuf::from("/tmp/framework")),
            frontend,
            force: false,
        })
        .unwrap();
        assert!(dir.join(expected_file).is_file(), "missing {expected_file}");
        let check_file = if frontend == new::Frontend::Topcoat {
            let web_mod = fs::read_to_string(dir.join("src/web/mod.rs")).unwrap();
            assert!(web_mod.contains("topcoat::runtime::SCRIPT"));
            assert!(web_mod.contains("runtime_assets"));
            let app_rs = fs::read_to_string(dir.join("src/app.rs")).unwrap();
            assert!(app_rs.contains("laravel_wasi_topcoat::routes"));
            dir.join("Cargo.toml")
        } else {
            let vite = fs::read_to_string(dir.join("vite.config.ts")).unwrap();
            assert!(vite.contains("outDir: 'public/build'"));
            assert!(vite.contains("manifest: 'manifest.json'"));
            assert!(vite.contains("resources/js/app.ts"));
            dir.join("package.json")
        };
        let contents = fs::read_to_string(check_file).unwrap();
        assert!(contents.contains(expected_snippet));
        let manifest_toml = fs::read_to_string(dir.join("laravel.toml")).unwrap();
        Manifest::from_toml_str(&manifest_toml).unwrap();
    }

    let _ = fs::remove_dir_all(&parent);
}

/// The `git` and `path` sources of the dependencies in a project's two manifests.
fn sources(project: &Path) -> BTreeSet<String> {
    ["Cargo.toml", "workers/Cargo.toml"]
        .iter()
        .flat_map(|file| {
            let manifest: toml::Table = fs::read_to_string(project.join(file))
                .unwrap()
                .parse()
                .unwrap();
            let by_target = manifest.get("target").and_then(toml::Value::as_table);
            by_target
                .into_iter()
                .flat_map(|targets| targets.values().map(|target| &target["dependencies"]))
                .chain([&manifest["dependencies"]])
                .flat_map(|dependencies| dependencies.as_table().unwrap().values())
                .filter_map(|dependency| dependency.get("git").or_else(|| dependency.get("path")))
                .map(|source| source.as_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        })
        .collect()
}

/// Cargo treats one crate from two places as two crates, and a type of one isn't the other's.
#[test]
fn new_projects_take_every_crate_from_one_place() {
    let parent = temp_dir("sources");
    let scaffold = |name: &str, frontend, framework_path: Option<PathBuf>| {
        new::scaffold(&new::NewOptions {
            name: name.into(),
            parent_dir: parent.clone(),
            framework_path,
            frontend,
            force: false,
        })
        .unwrap()
    };
    let repository = "https://github.com/laravel-wasi/laravel-wasi";
    let checkout = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();

    // Another checkout of the framework, next to the one that a checkout of this repository builds on.
    let around = parent.join("checkout");
    for name in ["platform", "topcoat"] {
        let dir = around.join("crates").join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("Cargo.toml"), "").unwrap();
    }
    for name in ["framework", "fork"] {
        fs::create_dir_all(around.join(name)).unwrap();
    }

    for frontend in [new::Frontend::InertiaReact, new::Frontend::Topcoat] {
        let project = scaffold(&format!("remote-{frontend}"), frontend, None);
        assert_eq!(
            sources(&project),
            BTreeSet::from(["..".to_owned(), repository.to_owned()])
        );

        // The framework in a checkout of this repository: its other crates are next to it.
        let local = Some(checkout.join("framework"));
        let project = scaffold(&format!("local-{frontend}"), frontend, local);
        for source in sources(&project) {
            assert!(
                source == ".." || Path::new(&source).starts_with(checkout),
                "{source}"
            );
        }

        // A checkout of the framework alone replaces the one this repository's crates come with.
        for (name, framework) in [("alone", "../framework"), ("beside", "../checkout/fork")] {
            let project = scaffold(
                &format!("{name}-{frontend}"),
                frontend,
                Some(PathBuf::from(framework)),
            );
            assert_eq!(
                sources(&project),
                BTreeSet::from([
                    "..".to_owned(),
                    repository.to_owned(),
                    framework.to_owned(),
                    format!("../{framework}"),
                    format!("../{framework}/crates/workers"),
                ])
            );
            let worker: toml::Table = fs::read_to_string(project.join("workers/Cargo.toml"))
                .unwrap()
                .parse()
                .unwrap();
            assert_eq!(
                worker["patch"][repository]["sqlx-wasi"]["path"].as_str(),
                Some(format!("../{framework}/crates/sqlx-wasi").as_str())
            );
        }
        let project = scaffold(
            &format!("submodule-{frontend}"),
            frontend,
            Some(PathBuf::from("../checkout/framework")),
        );
        assert!(!sources(&project).contains(repository));
    }

    let _ = fs::remove_dir_all(&parent);
}

#[test]
fn new_projects_have_a_worker() {
    let parent = temp_dir("worker");
    let project = new::scaffold(&new::NewOptions {
        name: "Demo_App".into(),
        parent_dir: parent.clone(),
        framework_path: None,
        frontend: new::Frontend::default(),
        force: false,
    })
    .unwrap();

    let read = |file: &str| fs::read_to_string(project.join(file)).unwrap();
    let manifest: toml::Table = read("workers/Cargo.toml").parse().unwrap();
    assert_eq!(
        manifest["dependencies"]["app"]["package"].as_str(),
        Some("Demo_App")
    );
    assert!(read("workers/src/lib.rs").contains("app::app::configure()"));

    // Login limits are counted in the cache, which every instance has to share.
    let app = Manifest::from_toml_str(&read("laravel.toml")).unwrap();
    assert!(app.database.contains_key("default"));
    assert!(
        read("database/migrations/0001_01_01_000001_create_cache_table.rs").contains("cache::")
    );
    assert!(read("src/app.rs").contains(".with_migrations(migrations())"));

    let wrangler = read("workers/wrangler.toml");
    let config: toml::Table = wrangler.parse().unwrap();
    assert_eq!(
        config["name"].as_str(),
        Some("demo-app"),
        "a `workers.dev` address takes no underscores or uppercase letters"
    );
    assert_eq!(config["main"].as_str(), Some("build/index.js"));
    assert!(!wrangler.contains("base64:"), "APP_KEY stays in .env");
    assert!(read(".gitignore").contains("/workers/.dev.vars"));

    // Its package has the scripts and styles of its pages too, from the same directory.
    let manifest = project.join("laravel.toml").display().to_string();
    package::run(&["workers".into(), "--manifest".into(), manifest.clone()]).unwrap();
    // The host creates the SQLite file when it starts, on a file system that is read-only but for these.
    package::run(&["ec2".into(), "--manifest".into(), manifest]).unwrap();
    assert!(
        read("dist/ec2/Demo_App.service")
            .contains("\nReadWritePaths=\"/srv/Demo_App/storage\" \"/srv/Demo_App/.laravel\"\n")
    );
    let packaged: toml::Table = read("dist/workers/wrangler.toml").parse().unwrap();
    assert_eq!(packaged["name"], config["name"]);
    for watched in config["build"]["watch_dir"].as_array().unwrap() {
        let directory = project.join("workers").join(watched.as_str().unwrap());
        assert!(directory.is_dir(), "{}", directory.display());
    }
    for (dir, config) in [("workers", config), ("dist/workers", packaged)] {
        assert_eq!(config["vars"]["CACHE_STORE"].as_str(), Some("database"));
        assert_eq!(config["vars"]["DATABASE_URL"].as_str(), Some("d1://DB"));
        let database = &config["d1_databases"][0];
        assert_eq!(database["binding"].as_str(), Some("DB"));
        assert_eq!(
            database["database_name"].as_str(),
            Some("demo-app-default"),
            "both deploy to one database"
        );
        assert!(
            database.get("database_id").is_none(),
            "Wrangler creates a database without one, and refuses one that doesn't exist"
        );
        let tables = read(&format!("{dir}/migrations/0001_create_cache_table.sql"));
        // The starter's are the ones its login limit is checked with.
        let starter = include_str!("../../starter/workers/migrations/0001_initial.sql");
        for statement in tables
            .split_inclusive(";\n")
            .map(|s| &s[s.find("CREATE").unwrap()..])
        {
            assert!(starter.contains(statement), "{statement}");
        }
        let assets = config["assets"]["directory"].as_str().unwrap();
        assert_eq!(
            fs::canonicalize(project.join(dir).join(assets)).unwrap(),
            fs::canonicalize(project.join("public")).unwrap()
        );
    }

    // A database that the Worker has already is packaged as it is, not replaced with a new one.
    let mine = wrangler.replace(
        "database_name = \"demo-app-default\"",
        "database_name = \"live\"\ndatabase_id = \"some-id\"\nmigrations_table = \"mine\"",
    );
    let mine = mine.replace(
        "migrations_dir = \"migrations\"",
        "migrations_dir = \"sql\"\nmigrations_pattern = \"sql/*/migration.sql\"",
    );
    fs::create_dir_all(project.join("workers/sql")).unwrap();
    fs::write(project.join("workers/wrangler.toml"), mine).unwrap();
    package::run(&[
        "workers".into(),
        "--force".into(),
        "--manifest".into(),
        project.join("laravel.toml").display().to_string(),
    ])
    .unwrap();
    let packaged: toml::Table = read("dist/workers/wrangler.toml").parse().unwrap();
    let database = &packaged["d1_databases"][0];
    assert_eq!(database["database_name"].as_str(), Some("live"));
    assert_eq!(database["database_id"].as_str(), Some("some-id"));
    assert_eq!(database["migrations_table"].as_str(), Some("mine"));
    assert_eq!(
        database["migrations_dir"].as_str(),
        Some("../../workers/sql")
    );
    assert_eq!(
        database["migrations_pattern"].as_str(),
        Some("../../workers/sql/*/migration.sql")
    );

    // One that can't be read isn't taken for a Worker without a database.
    fs::write(project.join("workers/wrangler.toml"), "[[d1_databases]").unwrap();
    let refused = package::run(&[
        "workers".into(),
        "--force".into(),
        "--manifest".into(),
        project.join("laravel.toml").display().to_string(),
    ])
    .unwrap_err();
    assert!(refused.contains("wrangler.toml"), "{refused}");

    // Wrangler names a database that has no name itself, and keeps it only if the package has none either.
    let repackage = || {
        package::run(&[
            "workers".into(),
            "--force".into(),
            "--manifest".into(),
            project.join("laravel.toml").display().to_string(),
        ])
    };
    fs::write(
        project.join("workers/wrangler.toml"),
        "[[d1_databases]]\nbinding = \"DB\"\n",
    )
    .unwrap();
    repackage().unwrap();
    let packaged: toml::Table = read("dist/workers/wrangler.toml").parse().unwrap();
    let database = packaged["d1_databases"][0].as_table().unwrap();
    assert!(!database.contains_key("database_name"), "{database}");

    fs::write(project.join("workers/wrangler.jsonc"), "{}").unwrap();
    let refused = repackage().unwrap_err();
    assert!(refused.contains("d1_database_id"), "{refused}");

    let _ = fs::remove_dir_all(&parent);
}

#[test]
fn make_generators_create_expected_files() {
    let dir = temp_dir("make");
    let path_str = dir.display().to_string();

    make::run(
        "make:model",
        &[
            "BlogPost".into(),
            "--migration".into(),
            "--factory".into(),
            "--policy".into(),
            "--path".into(),
            path_str.clone(),
        ],
    )
    .unwrap();
    let model = fs::read_to_string(dir.join("src/models/blog_post.rs")).unwrap();
    assert!(model.contains("pub struct BlogPost"));
    assert!(model.contains("#[factory(BlogPost)]"));
    assert!(model.contains("use crate::models::User;"));
    assert!(model.contains("#[policy]\nimpl BlogPostPolicy {"));
    assert!(model.contains("pub fn update(_user: &User, _blog_post: &BlogPost) -> bool"));

    let migrations: Vec<_> = fs::read_dir(dir.join("database/migrations"))
        .unwrap()
        .flatten()
        .collect();
    assert_eq!(migrations.len(), 1);
    let mig_text = fs::read_to_string(migrations[0].path()).unwrap();
    assert!(mig_text.contains(".create(\"blog_posts\""));

    // Irregular plural (`Person` -> `people`) and acronym (`HTTPRequest` -> `h_t_t_p_requests`)
    // match `framework/macros/model/src/model.rs`.
    make::run(
        "make:model",
        &[
            "Person".into(),
            "--migration".into(),
            "--path".into(),
            path_str.clone(),
        ],
    )
    .unwrap();
    make::run(
        "make:model",
        &[
            "HTTPRequest".into(),
            "--migration".into(),
            "--path".into(),
            path_str.clone(),
        ],
    )
    .unwrap();
    // A word whose plural is itself: `#[model]` reads `feedback`, not `feedbacks`.
    make::run(
        "make:model",
        &[
            "Feedback".into(),
            "--migration".into(),
            "--path".into(),
            path_str.clone(),
        ],
    )
    .unwrap();
    let mig_contents: Vec<String> = fs::read_dir(dir.join("database/migrations"))
        .unwrap()
        .flatten()
        .map(|e| fs::read_to_string(e.path()).unwrap())
        .collect();
    assert!(
        mig_contents
            .iter()
            .any(|s| s.contains(".create(\"people\"")),
        "expected irregular plural table `people`"
    );
    assert!(
        mig_contents
            .iter()
            .any(|s| s.contains(".create(\"feedback\"")),
        "expected uncountable table `feedback`"
    );
    assert!(
        mig_contents
            .iter()
            .any(|s| s.contains(".create(\"h_t_t_p_requests\"")),
        "expected framework-compatible acronym table `h_t_t_p_requests`"
    );

    make::run(
        "make:handler",
        &[
            "Posts".into(),
            "--resource".into(),
            "--path".into(),
            path_str.clone(),
        ],
    )
    .unwrap();
    let handler = fs::read_to_string(dir.join("src/http/handlers/posts.rs")).unwrap();
    assert!(handler.contains("pub async fn index"));
    assert!(handler.contains("pub async fn destroy"));

    make::run(
        "make:job",
        &["SendReceipt".into(), "--path".into(), path_str.clone()],
    )
    .unwrap();
    let job = fs::read_to_string(dir.join("src/jobs/send_receipt.rs")).unwrap();
    assert!(job.contains("#[derive(Queueable)]\npub struct SendReceipt;"));
    assert!(job.contains("#[job]\nimpl SendReceipt {"));

    make::run(
        "make:middleware",
        &["EnsureAdmin".into(), "--path".into(), path_str.clone()],
    )
    .unwrap();
    let middleware = fs::read_to_string(dir.join("src/http/middleware/ensure_admin.rs")).unwrap();
    assert!(middleware.contains("#[middleware]\npub async fn ensure_admin("));

    make::run(
        "make:policy",
        &[
            "Post".into(),
            "--model".into(),
            "Post".into(),
            "--path".into(),
            path_str.clone(),
        ],
    )
    .unwrap();
    let policy = fs::read_to_string(dir.join("src/policies/post_policy.rs")).unwrap();
    assert!(policy.contains("use crate::models::{Post, User};"));
    assert!(policy.contains("pub struct PostPolicy;\n\n#[policy]\nimpl PostPolicy {"));
    assert!(policy.contains("pub fn view_any(_user: &User) -> bool"));
    assert!(policy.contains("pub fn view(_user: &User, _post: &Post) -> bool"));
    assert!(!policy.contains("true"), "a new policy denies everything");

    // Without `--model`, a policy is for the model of its name, if the project has it.
    for (name, file, imports, view) in [
        (
            "BlogPost",
            "blog_post_policy.rs",
            "use crate::models::{BlogPost, User};",
            Some("pub fn view(_user: &User, _blog_post: &BlogPost) -> bool"),
        ),
        (
            "AdminPolicy",
            "admin_policy.rs",
            "use crate::models::User;",
            None,
        ),
    ] {
        make::run(
            "make:policy",
            &[name.into(), "--path".into(), path_str.clone()],
        )
        .unwrap();
        let policy = fs::read_to_string(dir.join("src/policies").join(file)).unwrap();
        assert!(policy.contains(imports), "{policy}");
        match view {
            Some(view) => assert!(policy.contains(view), "{policy}"),
            None => assert!(!policy.contains("fn view("), "{policy}"),
        }
    }

    // A policy for users names its two users apart.
    for (model, imports) in [("User", "User"), ("USER", "{USER, User}")] {
        make::run(
            "make:policy",
            &[
                "User".into(),
                "--model".into(),
                model.into(),
                "--force".into(),
                "--path".into(),
                path_str.clone(),
            ],
        )
        .unwrap();
        let policy = fs::read_to_string(dir.join("src/policies/user_policy.rs")).unwrap();
        assert!(policy.contains(&format!("use crate::models::{imports};")));
        assert!(policy.contains(&format!(
            "pub fn view(_user: &User, _model: &{model}) -> bool"
        )));
    }

    make::run(
        "make:command",
        &[
            "SyncStats".into(),
            "--signature".into(),
            "stats:sync".into(),
            "--path".into(),
            path_str.clone(),
        ],
    )
    .unwrap();
    let cmd = fs::read_to_string(dir.join("src/console/sync_stats.rs")).unwrap();
    assert!(cmd.contains("#[command(\"stats:sync\")]"));

    // Refuses a name that its file couldn't compile with.
    for (command, name) in [
        ("make:job", "Queueable"),
        ("make:job", "Self"),
        ("make:model", "super"),
        ("make:handler", "crate"),
        ("make:middleware", "Match"),
        ("make:command", "try"),
    ] {
        let refused = make::run(command, &[name.into(), "--path".into(), path_str.clone()]);
        assert!(refused.is_err(), "{command} {name}");
    }
    // A policy's file is named after more than that.
    make::run(
        "make:policy",
        &["Self".into(), "--path".into(), path_str.clone()],
    )
    .unwrap();
    let policy = fs::read_to_string(dir.join("src/policies/self_policy.rs")).unwrap();
    assert!(policy.contains("pub struct SelfPolicy"), "{policy}");

    // Refuses to overwrite without --force.
    assert!(
        make::run(
            "make:job",
            &["SendReceipt".into(), "--path".into(), path_str]
        )
        .is_err()
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn build_plan_builds_correct_command_specs() {
    let dir = temp_dir("build");
    let project = new::scaffold(&new::NewOptions {
        name: "sample".into(),
        parent_dir: dir.clone(),
        framework_path: None,
        frontend: new::Frontend::default(),
        force: false,
    })
    .unwrap();
    let manifest = project.join("laravel.toml");

    let wasi = build::resolve_plan(Some(&manifest), Some(TargetKind::Wasi), None, None).unwrap();
    let spec = build::build_command_spec(&wasi).unwrap();
    assert_eq!(spec.program, "cargo");
    assert!(spec.args.contains(&"wasm32-wasip2".to_owned()));
    assert!(
        spec.env
            .iter()
            .any(|(k, v)| k == "RUSTFLAGS" && v.contains("tokio_unstable"))
    );
    assert!(
        wasi.expected_artifact
            .as_ref()
            .unwrap()
            .ends_with("target/wasm32-wasip2/release/sample.wasm")
    );

    let wasi_dev = build::resolve_plan(
        Some(&manifest),
        Some(TargetKind::Wasi),
        Some(BuildProfile::Dev),
        None,
    )
    .unwrap();
    assert!(
        wasi_dev
            .expected_artifact
            .as_ref()
            .unwrap()
            .ends_with("target/wasm32-wasip2/debug/sample.wasm")
    );

    let workers = build::resolve_plan(
        Some(&manifest),
        Some(TargetKind::Workers),
        Some(BuildProfile::Dev),
        None,
    )
    .unwrap();
    let spec = build::build_command_spec(&workers).unwrap();
    assert_eq!(spec.program, "worker-build");
    assert_eq!(spec.args, vec!["--dev"]);
    assert_eq!(spec.dir, project.join("workers"));
    assert_eq!(
        workers.expected_artifact,
        Some(project.join("workers/build/index.js"))
    );
    assert!(
        spec.env
            .iter()
            .any(|(k, v)| k == "RUSTFLAGS" && v.contains("getrandom_backend"))
    );

    let native =
        build::resolve_plan(Some(&manifest), Some(TargetKind::Native), None, None).unwrap();
    let spec = build::build_command_spec(&native).unwrap();
    assert_eq!(spec.program, "cargo");
    assert_eq!(spec.args, vec!["build", "--release"]);

    // Features reach every target's build, or are refused: never dropped. The `workers/` crate passes
    // on those that are the application's.
    let worker_manifest = project.join("workers/Cargo.toml");
    let mut worker = fs::read_to_string(&worker_manifest).unwrap();
    worker.push_str("\n[features]\nown = []\nshared = []\n");
    fs::write(&worker_manifest, worker).unwrap();
    let application_manifest = project.join("Cargo.toml");
    let mut application = fs::read_to_string(&application_manifest).unwrap();
    application = application.replace(
        "[dependencies]\n",
        "[dependencies]\nmailer = { path = \"mailer\" }\n",
    );
    application.push_str("\n[features]\nextra = []\nshared = []\n");
    fs::write(&application_manifest, application).unwrap();
    let features = Some("extra,own,shared".to_owned());
    for (target, passed) in [
        (TargetKind::Wasi, "extra,own,shared"),
        (TargetKind::Workers, "app/extra,own,shared,app/shared"),
        (TargetKind::Native, "extra,own,shared"),
    ] {
        let plan =
            build::resolve_plan(Some(&manifest), Some(target), None, features.clone()).unwrap();
        let spec = build::build_command_spec(&plan).unwrap();
        assert!(
            spec.args
                .windows(2)
                .any(|pair| pair == ["--features", passed]),
            "{target:?}: {:?}",
            spec.args
        );
    }
    // A crate can't name a feature of its dependency's dependency.
    let nested = Some("mailer/smtp".to_owned());
    let plan =
        build::resolve_plan(Some(&manifest), Some(TargetKind::Workers), None, nested).unwrap();
    let refused = build::build_command_spec(&plan).unwrap_err();
    assert!(refused.contains("`mailer/smtp`"), "{refused}");

    let mut custom = build::resolve_plan(Some(&manifest), None, None, features).unwrap();
    custom.custom_command = Some("make component".into());
    let refused = build::build_command_spec(&custom).unwrap_err();
    assert!(refused.contains("`--features`"), "{refused}");
    custom.features = None;
    assert_eq!(build::build_command_spec(&custom).unwrap().program, "sh");

    // It runs in the project, so it may leave a Worker there as well as in `workers/`.
    let mut custom =
        build::resolve_plan(Some(&manifest), Some(TargetKind::Workers), None, None).unwrap();
    for dir in ["build", "workers/build"] {
        custom.custom_command = Some(format!("mkdir {dir} && touch {dir}/index.js"));
        assert_eq!(
            build::execute(&custom).unwrap(),
            Some(project.join(dir).join("index.js"))
        );
    }

    // Neither a `workers/` crate of another kind nor the application of a project made before `new`
    // added that crate is one a Worker is built from.
    let package_workers = [
        "workers".to_owned(),
        "--manifest".to_owned(),
        manifest.display().to_string(),
    ];
    for reason in ["crate-type", "has no `workers/` crate"] {
        if reason == "crate-type" {
            fs::write(&worker_manifest, "[package]\nname = \"mail-workers\"\n").unwrap();
        } else {
            fs::remove_dir_all(project.join("workers")).unwrap();
        }
        let plan =
            build::resolve_plan(Some(&manifest), Some(TargetKind::Workers), None, None).unwrap();
        assert_eq!(build::build_command_spec(&plan).unwrap().dir, project);
        let refused = build::execute(&plan).unwrap_err();
        assert!(refused.contains(reason), "{refused}");
        let refused = package::run(&package_workers).unwrap_err();
        assert!(refused.contains(reason), "{refused}");
        assert!(!project.join("dist").exists());
    }

    // A project that is a Worker itself builds as one, whatever its `workers/` crate is.
    let mut application = fs::read_to_string(project.join("Cargo.toml")).unwrap();
    application = application.replace("[lib]\n", "[lib]\ncrate-type = [\"cdylib\", \"rlib\"]\n");
    fs::write(project.join("Cargo.toml"), application).unwrap();
    package::run(&package_workers).unwrap();
    assert!(project.join("dist/workers/wrangler.toml").is_file());

    let _ = fs::remove_dir_all(&dir);
}

/// Cargo builds in another directory here, which `build` copies the component from.
#[cfg(unix)]
#[test]
fn commands_say_when_they_use_an_old_component() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = temp_dir("old-component");
    let artifact = dir.join("app/target/wasm32-wasip2/release/app.wasm");
    let built = dir.join("shared/wasm32-wasip2/release/app.wasm");
    fs::create_dir_all(artifact.parent().unwrap()).unwrap();
    fs::create_dir_all(built.parent().unwrap()).unwrap();
    fs::write(&artifact, "old").unwrap();
    fs::write(
        dir.join("app/laravel.toml"),
        "[app]\nname = 'app'\ncomponent = 'target/wasm32-wasip2/release/app.wasm'\n",
    )
    .unwrap();
    let cargo = dir.join("bin/cargo");
    fs::create_dir_all(dir.join("bin")).unwrap();
    fs::write(&cargo, "#!/bin/sh\necho \"$MESSAGE\"\n").unwrap();
    fs::set_permissions(&cargo, fs::Permissions::from_mode(0o755)).unwrap();
    let laravel_wasi = |args: &[&str], made: &std::path::Path| {
        let path = std::env::var("PATH").unwrap();
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_laravel-wasi"))
            .args(args)
            .current_dir(dir.join("app"))
            .env("PATH", format!("{}:{path}", dir.join("bin").display()))
            .env(
                "MESSAGE",
                format!(r#"{{"filenames": ["{}"]}}"#, made.display()),
            )
            .output()
            .unwrap();
        String::from_utf8(output.stderr).unwrap()
    };

    // Cargo didn't build what the manifest names, though another project that shares the directory did...
    fs::write(&built, "another").unwrap();
    let error = laravel_wasi(&["build"], &built.with_file_name("libapp.rlib"));
    assert!(error.contains("is from an earlier one"), "{error}");
    assert_eq!(fs::read_to_string(&artifact).unwrap(), "old");

    // ...and once it did, that's copied, until it's built again without `laravel-wasi build`.
    fs::write(&built, "new").unwrap();
    assert_eq!(laravel_wasi(&["build"], &built), "");
    assert_eq!(fs::read_to_string(&artifact).unwrap(), "new");
    let commands: [&[&str]; 3] = [
        &["route:list"],
        &["serve", "--no-build", "--no-watch"],
        &["package", "oci", "--force"],
    ];
    let outdated = || {
        commands.map(|command| laravel_wasi(command, &built).contains("has changed since it was"))
    };
    assert_eq!(outdated(), [false; 3]);
    // Cargo can also bring back an earlier build, with its earlier time.
    let earlier =
        fs::metadata(&built).unwrap().modified().unwrap() - std::time::Duration::from_secs(5);
    let file = fs::File::options().write(true).open(&built).unwrap();
    file.set_modified(earlier).unwrap();
    assert_eq!(outdated(), [true; 3]);
    assert_eq!(laravel_wasi(&["build"], &built), "");
    assert_eq!(outdated(), [false; 3]);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn doctor_runs_and_reports_rustc() {
    let checks = doctor::diagnose();
    assert!(checks.iter().any(|c| c.name.starts_with("rustc") && c.ok));
}

#[tokio::test]
async fn help_and_version_succeed() {
    assert_eq!(
        laravel_wasi_cli::run(&["--help".into()]).await,
        ExitCode::SUCCESS
    );
    assert_eq!(
        laravel_wasi_cli::run(&["--version".into()]).await,
        ExitCode::SUCCESS
    );
}

#[tokio::test]
async fn build_accepts_release_and_dev_shorthand_flags() {
    let dir = temp_dir("build-shorthand");
    let manifest = dir.join("laravel.toml");
    fs::write(
        &manifest,
        "[app]\nname = \"shorthand-app\"\ncomponent = \"target/wasm32-wasip2/release/shorthand-app.wasm\"\n",
    )
    .unwrap();

    for flag in ["--release", "--dev"] {
        assert_eq!(
            laravel_wasi_cli::run(&[
                "build".into(),
                "--manifest".into(),
                manifest.to_string_lossy().into_owned(),
                "--target".into(),
                "native".into(),
                flag.into(),
                "--dry-run".into(),
            ])
            .await,
            ExitCode::SUCCESS,
            "build {flag} --dry-run should succeed"
        );
    }

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn package_generates_all_seven_targets_and_guards_overwrites() {
    let dir = temp_dir("package-all");
    let manifest_path = dir.join("laravel.toml");
    fs::write(
        &manifest_path,
        r#"
[app]
name = "packaged-app"
component = "target/wasm32-wasip2/release/packaged-app.wasm"

[database.default]
driver = "d1"

[kv.default]
driver = "sqlite"

[storage.disks.uploads]
driver = "r2"
bucket = "packaged-uploads"

[schedule]
enabled = true
crons = ["* * * * *"]

[variables]
APP_NAME = "Packaged App"
APP_KEY = { env = "APP_KEY", secret = true }
"#,
    )
    .unwrap();

    // Seed a SQL migration to verify `workers` copies it into `migrations/`.
    let mig_dir = dir.join("database").join("migrations");
    fs::create_dir_all(&mig_dir).unwrap();
    fs::write(
        mig_dir.join("0001_users.sql"),
        "CREATE TABLE users (id INTEGER PRIMARY KEY);\n",
    )
    .unwrap();

    let manifest_arg = manifest_path.to_string_lossy().into_owned();
    for target in ["spin", "workers", "oci", "ec2", "lambda", "azure", "gcp"] {
        let out = dir.join("out").join(target);
        let code = laravel_wasi_cli::run(&[
            "package".into(),
            target.into(),
            "--manifest".into(),
            manifest_arg.clone(),
            "--out".into(),
            out.to_string_lossy().into_owned(),
        ])
        .await;
        assert_eq!(code, ExitCode::SUCCESS, "target `{target}` failed");
    }

    assert!(dir.join("out/spin/spin.toml").is_file());
    let spin_toml = fs::read_to_string(dir.join("out/spin/spin.toml")).unwrap();
    assert!(
        spin_toml.contains("source = \"../../target/wasm32-wasip2/release/packaged-app.wasm\""),
        "unexpected spin.toml:\n{spin_toml}"
    );
    assert!(dir.join("out/workers/wrangler.toml").is_file());
    let wrangler_toml = fs::read_to_string(dir.join("out/workers/wrangler.toml")).unwrap();
    assert!(
        wrangler_toml.contains("main = \"../../build/worker/shim.mjs\""),
        "unexpected wrangler.toml:\n{wrangler_toml}"
    );
    assert!(
        !wrangler_toml.contains("cwd = "),
        "root-crate wrangler.toml should not override cwd:\n{wrangler_toml}"
    );
    assert!(dir.join("out/workers/migrations/0001_users.sql").is_file());
    assert!(dir.join("out/oci/Dockerfile").is_file());
    assert!(dir.join("out/oci/.dockerignore").is_file());
    assert!(dir.join("out/ec2/packaged-app.service").is_file());
    assert!(dir.join("out/ec2/packaged-app.env.example").is_file());
    assert!(dir.join("out/lambda/Dockerfile").is_file());
    assert!(dir.join("out/lambda/.dockerignore").is_file());
    assert!(dir.join("out/lambda/template.yaml").is_file());
    let lambda_sam = fs::read_to_string(dir.join("out/lambda/template.yaml")).unwrap();
    assert!(
        lambda_sam.contains("DockerContext: ../..")
            && lambda_sam.contains("Dockerfile: out/lambda/Dockerfile"),
        "unexpected lambda template.yaml:\n{lambda_sam}"
    );
    assert!(dir.join("out/azure/host.json").is_file());
    assert!(dir.join("out/azure/http/function.json").is_file());
    assert!(dir.join("out/gcp/Dockerfile").is_file());
    assert!(dir.join("out/gcp/service.yaml").is_file());

    // Without `--force`, re-running refuses to overwrite.
    let out_spin = dir.join("out/spin").to_string_lossy().into_owned();
    let refused = laravel_wasi_cli::run(&[
        "package".into(),
        "spin".into(),
        "--manifest".into(),
        manifest_arg.clone(),
        "--out".into(),
        out_spin.clone(),
    ])
    .await;
    assert_eq!(refused, ExitCode::FAILURE);

    // With `--force`, re-running succeeds.
    let forced = laravel_wasi_cli::run(&[
        "package".into(),
        "spin".into(),
        "--manifest".into(),
        manifest_arg,
        "--out".into(),
        out_spin,
        "--force".into(),
    ])
    .await;
    assert_eq!(forced, ExitCode::SUCCESS);

    let _ = fs::remove_dir_all(&dir);
}

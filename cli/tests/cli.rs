use std::fs;
use std::path::PathBuf;
use std::process::ExitCode;

use laravel_wasi_cli::{build, doctor, make, new};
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
            assert!(app_rs.contains("laravel_wasi_topcoat::runtime_script"));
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
    assert!(model.contains("#[policy]"));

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
    assert!(dir.join("src/jobs/send_receipt.rs").is_file());

    make::run(
        "make:middleware",
        &["EnsureAdmin".into(), "--path".into(), path_str.clone()],
    )
    .unwrap();
    assert!(dir.join("src/http/middleware/ensure_admin.rs").is_file());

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
    assert!(policy.contains("pub struct PostPolicy"));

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

    // Features reach every target's build, or are refused: never dropped.
    let features = Some("extra".to_owned());
    for target in [TargetKind::Wasi, TargetKind::Workers, TargetKind::Native] {
        let plan =
            build::resolve_plan(Some(&manifest), Some(target), None, features.clone()).unwrap();
        let spec = build::build_command_spec(&plan).unwrap();
        assert!(
            spec.args
                .windows(2)
                .any(|pair| pair == ["--features", "extra"]),
            "{target:?}: {:?}",
            spec.args
        );
    }
    let mut custom = build::resolve_plan(Some(&manifest), None, None, features).unwrap();
    custom.custom_command = Some("make component".into());
    let refused = build::build_command_spec(&custom).unwrap_err();
    assert!(refused.contains("`--features`"), "{refused}");
    custom.features = None;
    assert_eq!(build::build_command_spec(&custom).unwrap().program, "sh");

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

#!/usr/bin/env python3
"""End-to-end check of the applications `laravel-wasi new` makes and of what `laravel-wasi make:*` writes.

The applications use this checkout's crates, not the published ones. Verifies:
  1. Something from every generator, in a new Inertia application that uses it the way an application
     does: resource handlers behind the middleware, a migrated model with its factory, policies, a
     dispatched job and a command.
  2. That application, and a new Topcoat one, answer on WASI under `laravel-wasi serve`.
  3. Both answer on Cloudflare Workers too, in workerd (wrangler's local runtime).
  4. Once the tables are migrated, a login added to the application is limited on both, with the settings
     it was created with.

Needs the WASI SDK (scripts/install-wasi-sdk.sh), `worker-build` (cargo install worker-build) and `npx`.
"""

from __future__ import annotations

import http.client
import json
import os
import re
import shutil
import signal
import socket
import subprocess
import tempfile
import time
from collections.abc import Callable
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
WRANGLER = ["npx", "--yes", "wrangler@4.170.0"]

# What an application's author writes around the generated files.
AUTHOR_FILES = {
    "src/lib.rs": """\
pub mod app;
pub mod console;
pub mod http;
pub mod jobs;
pub mod models;
pub mod policies;
pub mod routes;
""",
    "src/console/mod.rs": "pub mod inspire;\npub mod sync_stats;\n",
    "src/http/handlers/mod.rs": "pub mod about;\npub mod login;\npub mod posts;\npub mod welcome;\n",
    "src/http/handlers/login.rs": """\
use laravel::auth::Auth;
use laravel::hash::Password;
use laravel::prelude::*;

use crate::models::User;

#[laravel::input]
#[validate(anyone)]
pub struct Login {
    #[validate(required, email)]
    pub email: String,
    #[validate(required)]
    pub password: Password,
}

pub async fn store(auth: Auth<User>, Valid(form): Valid<Login>) -> laravel::Result<impl IntoResponse> {
    auth.attempt(&form.email, &form.password).await?;
    Ok("welcome back")
}
""",
    "src/http/middleware/mod.rs": "pub mod ensure_admin;\npub mod handle_inertia_requests;\n",
    "src/jobs/mod.rs": "pub mod send_receipt;\n",
    "src/models/mod.rs": """\
pub mod post;
pub mod user;

pub use post::{Post, PostFactory, PostPolicy};
pub use user::{User, UserFactory};
""",
    "src/policies/mod.rs": "pub mod admin_policy;\npub mod post_policy;\npub mod user_policy;\n",
    "src/routes/web.rs": """\
use laravel::routing::{Router, resource};

use crate::http::handlers::{about, login, posts, welcome};
use crate::http::middleware::ensure_admin::ensure_admin;

pub fn routes(route: &mut Router) {
    route.get("/", welcome::show);
    route.get("/about", about::show);
    route.post("/login", login::store);
    route.middleware(ensure_admin).group(|route| {
        resource!(posts);
    });
}
""",
    "tests/generated.rs": """\
use app::jobs::send_receipt::SendReceipt;
use app::models::{Post, PostPolicy, User};
use app::policies::{admin_policy, post_policy, user_policy};
use laravel::testing::prelude::*;

fn create() -> Application {
    app::app::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("APP_KEY", "base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="),
            ("BCRYPT_ROUNDS", "4"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("QUEUE_CONNECTION", "sync"),
        ])
        .refresh_database()
        .create()
}

#[laravel::test(app = create)]
async fn handlers_answer_behind_the_middleware(app: Application) {
    app.get("/").await.assert_ok();
    app.get("/about").await.assert_ok().assert_see("about");
    app.get("/posts").await.assert_ok();
    app.post("/posts").await.assert_created();
    app.get("/posts/7").await.assert_ok().assert_see("posts #7");
    app.delete("/posts/7").await.assert_no_content();
}

#[laravel::test(app = create)]
async fn policies_deny_until_they_are_filled_in(_app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;
    let post = Post::factory().create().await?;

    assert!(!user.can(PostPolicy::view_any, ()).await?);
    assert!(!user.can(PostPolicy::update, &post).await?);
    assert!(!user.can(post_policy::PostPolicy::delete, &post).await?);
    assert!(!user.can(user_policy::UserPolicy::view, &user).await?);
    assert!(!user.can(admin_policy::AdminPolicy::create, ()).await?);
    Ok(())
}

#[laravel::test(app = create)]
async fn the_job_and_the_command_run(app: Application) -> laravel::Result<()> {
    laravel::queue::dispatch(SendReceipt).await?;
    app.command("stats:sync").await.assert_successful();
    Ok(())
}
""",
}


def run(cmd: list[str], cwd: Path = ROOT) -> None:
    print(f"+ {' '.join(cmd)}", flush=True)
    subprocess.run(cmd, cwd=cwd, check=True)


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


def build_cli() -> Path:
    # A debug build would take minutes to compile an application's component, not seconds.
    run(["cargo", "build", "--release", "--locked", "-p", "laravel-wasi-cli"])
    metadata = subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--no-deps"], cwd=ROOT, check=True, stdout=subprocess.PIPE
    )
    return Path(json.loads(metadata.stdout)["target_directory"]) / "release" / "laravel-wasi"


def make_everything(cli: Path, app: Path) -> None:
    """Runs every generator, then writes the lines and the tests around what they made."""
    # The starter's users can log in, which policies ask of them.
    for file in ("src/models/user.rs", "database/migrations/0001_01_01_000000_create_users_table.rs"):
        (app / file).parent.mkdir(parents=True, exist_ok=True)
        shutil.copy(ROOT / "starter" / file, app / file)
    for command in (
        "make:model Post --migration --factory --policy",
        "make:policy Post",
        "make:policy User --model User",
        "make:policy Admin",
        "make:handler Posts --resource",
        "make:handler About",
        "make:migration add_notes",
        "make:job SendReceipt",
        "make:middleware EnsureAdmin",
        "make:command SyncStats --signature stats:sync",
    ):
        run([str(cli), *command.split()], cwd=app)
    for file, text in AUTHOR_FILES.items():
        (app / file).parent.mkdir(parents=True, exist_ok=True)
        (app / file).write_text(text, encoding="utf-8")
    # A login: who logs in, and the users' table on D1, which takes SQL. The rest is as `new` wrote it.
    config = (app / "src/app.rs").read_text(encoding="utf-8")
    line = "        .with_migrations(migrations())\n"
    assert config.count(line) == 1, config
    auth = "        .with_auth(|auth, _| {\n            auth.session::<laravel::model::Users<crate::models::User>>();\n        })\n"
    (app / "src/app.rs").write_text(config.replace(line, line + auth), encoding="utf-8")
    schema = (ROOT / "starter/workers/migrations/0001_initial.sql").read_text(encoding="utf-8")
    users = re.search(r"CREATE TABLE IF NOT EXISTS `users`.*?;\n", schema, re.DOTALL)
    assert users, schema
    (app / "workers/migrations/0002_create_users_table.sql").write_text(users.group(0), encoding="utf-8")
    with (app / ".env").open("a", encoding="utf-8") as env:
        env.write("BCRYPT_ROUNDS=4\n")


def request(port: int, method: str, path: str, body: str = "", headers: dict[str, str] | None = None) -> tuple[int, str]:
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=30)
    try:
        conn.request(method, path, body=body.encode(), headers=headers or {})
        resp = conn.getresponse()
        return resp.status, resp.read().decode("utf-8", errors="replace")
    finally:
        conn.close()


def stop(proc: subprocess.Popen[bytes]) -> None:
    """Stops a server and everything it started, which is in its process group."""
    for sig in (signal.SIGTERM, signal.SIGKILL):
        try:
            os.killpg(proc.pid, sig)
        except (ProcessLookupError, PermissionError):
            # Nothing of it is left. macOS says so with either.
            break
        try:
            proc.wait(timeout=30)
        except subprocess.TimeoutExpired:
            continue
    proc.wait()


def check_served(cmd: list[str], cwd: Path, port: int, check: Callable[[int], None]) -> None:
    """Runs a server and calls `check` once the application answers on `port`."""
    print(f"+ {' '.join(cmd)}", flush=True)
    log = cwd / "smoke.log"
    with log.open("w", encoding="utf-8") as out:
        # In a process group of its own, to reach what `npx` starts too.
        proc = subprocess.Popen(cmd, cwd=cwd, stdout=out, stderr=subprocess.STDOUT, start_new_session=True)
    try:
        # A busy machine still needs a while to compile the component.
        deadline = time.monotonic() + 300
        while True:
            try:
                status, body = request(port, "GET", "/api/health")
                break
            except (OSError, http.client.HTTPException):
                if proc.poll() is not None or time.monotonic() > deadline:
                    raise RuntimeError("the application was never served") from None
                time.sleep(0.5)
        assert (status, body) == (200, "ok"), f"GET /api/health: {status} {body[:400]}"
        check(port)
    except BaseException:
        print(log.read_text(encoding="utf-8", errors="replace"), flush=True)
        raise
    finally:
        stop(proc)


def serve_wasi(cli: Path, app: Path, check: Callable[[int], None]) -> None:
    build = [str(cli), "build", "--target", "wasi", "--dev"]
    migrate = [str(cli), "migrate", "--component", f"target/wasm32-wasip2/debug/{app.name}.wasm"]
    run(build, cwd=app)
    run(migrate, cwd=app)
    # A migration added after that build is in the next.
    run([str(cli), "make:migration", "create_late_table"], cwd=app)
    run(build, cwd=app)
    output = subprocess.run(
        migrate, cwd=app, check=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True
    ).stdout
    assert "create_late_table" in output, output
    port = free_port()
    cmd = [str(cli), "serve", "--profile", "dev", "--no-watch", "--listen", f"127.0.0.1:{port}"]
    check_served(cmd, app, port, check)


def serve_workers(cli: Path, app: Path, check: Callable[[int], None], migrate: bool) -> None:
    run([str(cli), "build", "--target", "workers", "--dev"], cwd=app)
    workers = app / "workers"
    # Without its `[build]`, wrangler serves what `laravel-wasi build` made, not a release build of its own.
    config = (workers / "wrangler.toml").read_text(encoding="utf-8")
    config, removed = re.subn(r"^\[build\]\n.*?^(?=\[)", "", config, flags=re.DOTALL | re.MULTILINE)
    assert removed == 1, config
    # A packaged Worker binds a database by its name in `laravel.toml`, which can be another.
    for binding in ('"d1://DB"', 'binding = "DB"'):
        assert config.count(binding) == 1, config
        config = config.replace(binding, binding.replace("DB", "SHOP"))
    (workers / "smoke.toml").write_text(config, encoding="utf-8")
    if migrate:
        run([*WRANGLER, "d1", "migrations", "apply", "SHOP", "--local", "--config", "smoke.toml"], cwd=workers)
    port = free_port()
    cmd = [*WRANGLER, "dev", "--local", "--config", "smoke.toml", "--env-file", "../.env"]
    check_served([*cmd, "--ip", "127.0.0.1", "--port", str(port)], workers, port, check)


def check_inertia(port: int) -> None:
    status, page = request(port, "GET", "/")
    assert status == 200 and '"component":"Welcome"' in page, f"GET /: {status} {page[:400]}"
    script = re.search(r'src="(/build/[^"]+)"', page)
    assert script, f"the page names no script: {page[:400]}"
    status, _ = request(port, "GET", script.group(1))
    assert status == 200, f"GET {script.group(1)}: {status}"
    status, body = request(port, "GET", "/posts/7")
    assert (status, body) == (200, "posts #7"), f"GET /posts/7: {status} {body[:400]}"
    # Every request gets a new instance on WASI, so this counts only what they share.
    headers = {"Content-Type": "application/json", "Accept": "application/json", "Sec-Fetch-Site": "same-origin"}
    guess = json.dumps({"email": "nobody@example.com", "password": "wrong-password"})
    answers = [request(port, "POST", "/login", guess, headers) for _ in range(6)]
    assert [status for status, _ in answers] == [422] * 5 + [429], f"POST /login: {answers}"


def check_topcoat(port: int) -> None:
    status, page = request(port, "GET", "/")
    assert status == 200 and "<h1>" in page, f"GET /: {status} {page[:400]}"
    script = re.search(r"/_topcoat/assets/topcoat-[0-9a-f]+\.js", page)
    procedure = re.search(r"/_topcoat/runtime/procedures/[A-Za-z0-9_-]+", page)
    assert script and procedure, f"the page names no script or procedure: {page[:400]}"
    status, _ = request(port, "GET", script.group(0))
    assert status == 200, f"GET {script.group(0)}: {status}"
    headers = {"Content-Type": "application/json", "Sec-Fetch-Site": "same-origin"}
    status, body = request(port, "POST", procedure.group(0), '[{"t":"u32","bits":32,"v":"41"}]', headers)
    assert status == 200 and '"42"' in body, f"POST {procedure.group(0)}: {status} {body[:400]}"


def main() -> None:
    os.environ.setdefault("WASI_SDK_PATH", str(ROOT / ".wasi-sdk"))
    os.environ["WRANGLER_SEND_METRICS"] = "false"
    cli = build_cli()
    with tempfile.TemporaryDirectory(prefix="laravel-wasi-new-app-") as tmp:
        # rustup looks for it in the directories above an application.
        shutil.copy(ROOT / "rust-toolchain.toml", tmp)
        for frontend, check in (("inertia-react", check_inertia), ("topcoat", check_topcoat)):
            app = Path(tmp).resolve() / f"new-{frontend}"
            new = [str(cli), "new", app.name, "--frontend", frontend, "--path", str(app.parent)]
            run([*new, "--framework-path", str(ROOT / "framework")])
            # The dependencies this repository builds with, so a new release of one can't fail this check.
            # No lockfile here has all of a Topcoat application's: a few, such as `rusqlite`, are the newest.
            lockfile = ROOT / ("Cargo.lock" if frontend == "topcoat" else "starter/Cargo.lock")
            for crate in (app, app / "workers"):
                shutil.copy(lockfile, crate / "Cargo.lock")
            if frontend != "topcoat":
                make_everything(cli, app)
                run(["cargo", "test"], cwd=app)
                print("ok   an application can use what every generator writes", flush=True)
            else:
                # Its SQLite database can have another name.
                config = (app / "laravel.toml").read_text(encoding="utf-8")
                for default in ("[database.default]", "wasi-sqlite://default"):
                    assert config.count(default) == 1, config
                    config = config.replace(default, default.replace("default", "shop"))
                (app / "laravel.toml").write_text(config, encoding="utf-8")
            serve_wasi(cli, app, check)
            print(f"ok   a new {frontend} application answers on WASI", flush=True)
            # The other one has no tables there, and answers without them.
            serve_workers(cli, app, check, migrate=frontend != "topcoat")
            print(f"ok   a new {frontend} application answers on Cloudflare Workers", flush=True)


if __name__ == "__main__":
    main()

//! Cloudflare Workers entrypoint for `conformance/app`.

laravel::main!(conformance_app::configure());

use std::path::Path;

use wit_parser::{Resolve, WorldItem, WorldKey};

#[test]
fn the_http_app_world_resolves_with_its_frozen_imports_and_export() {
    let wit = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../wit");
    let mut resolve = Resolve::default();
    let (package, _) = resolve.push_dir(&wit).expect("`wit/` resolves");
    let world = resolve
        .select_world(package, Some("http-app"))
        .expect("the `http-app` world");
    let world = &resolve.worlds[world];

    let names = |items: &indexmap::IndexMap<WorldKey, WorldItem>| -> Vec<String> {
        items
            .keys()
            .map(|key| resolve.name_world_key(key))
            .collect()
    };
    let imports = names(&world.imports);
    for import in [
        "fermyon:spin/sqlite@2.0.0",
        "fermyon:spin/key-value@2.0.0",
        "fermyon:spin/variables@2.0.0",
        "wasi:sockets/tcp@0.2.0",
        "wasi:clocks/monotonic-clock@0.2.0",
        "wasi:random/random@0.2.0",
    ] {
        assert!(
            imports.iter().any(|name| name == import),
            "missing import {import}"
        );
    }
    assert_eq!(names(&world.exports), ["wasi:http/incoming-handler@0.2.0"]);
}

#[test]
fn the_host_app_world_adds_only_the_hosts_blob_interface() {
    let wit = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../wit");
    let mut resolve = Resolve::default();
    let (package, _) = resolve.push_dir(&wit).expect("`wit/` resolves");
    let imports = |name| {
        let world = resolve.select_world(package, Some(name)).expect(name);
        resolve.worlds[world]
            .imports
            .keys()
            .map(|key| resolve.name_world_key(key))
            .collect::<std::collections::BTreeSet<_>>()
    };
    let added: Vec<_> = imports("host-app")
        .difference(&imports("http-app"))
        .cloned()
        .collect();
    assert_eq!(added, ["laravel-wasi:blob/store@0.1.0"]);
}

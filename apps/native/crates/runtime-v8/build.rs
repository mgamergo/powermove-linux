use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, env, fs, path::Path};

fn read(path: &Path) -> String {
    println!("cargo:rerun-if-changed={}", path.display());
    fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

// The checker runs with noLib. Fold the transitive references into one
// deterministic file in filename order, retaining the upstream licenses.
fn declarations(lib: &Path) -> String {
    let mut files = BTreeMap::new();
    let mut pending = vec!["lib.es2022.d.ts".to_owned()];
    while let Some(name) = pending.pop() {
        if files.contains_key(&name) {
            continue;
        }
        let source = read(&lib.join(&name));
        let mut body = format!("// ---- {name}\n");
        for line in source.lines() {
            if let Some(reference) = line.strip_prefix("/// <reference lib=\"") {
                let (id, _) = reference.split_once('"').expect("TypeScript lib name");
                assert!(id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.'));
                pending.push(format!("lib.{id}.d.ts"));
            } else if !line.starts_with("/// <reference") {
                body.push_str(line);
                body.push('\n');
            }
        }
        files.insert(name, body);
    }
    let mut output = String::from(
        "// TypeScript 5.9.3 lib.es2022.d.ts and the libs it references, concatenated (see PROVENANCE.md).\n",
    );
    output.extend(files.into_values());
    output
}

fn embed_checker() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let root = if manifest.ends_with("isolated") {
        manifest.parent().unwrap()
    } else {
        manifest
    };
    let js = root.join("../../js");
    let lib = ["v4", "compat", "remote-dom"]
        .into_iter()
        .map(|name| js.join(name).join("node_modules/typescript/lib"))
        .find(|path| path.join("typescript.js").is_file())
        .expect("Install TypeScript 5.9.3 first (cd apps/native/js/v4 && bun install --frozen-lockfile)");
    let out = env::var_os("OUT_DIR").unwrap();
    for (name, source, digest) in [
        (
            "typescript.js",
            read(&lib.join("typescript.js")),
            "3ae902c92cc44dace175c0e69e13a4b0899f6983c6121d76b9ab8dd5795e7675",
        ),
        (
            "lib.es2022.d.ts",
            declarations(&lib),
            "c41daae2654f33d46fd2c348df71e71bd38cb39a10e4555162d8a5942015e2fb",
        ),
    ] {
        assert_eq!(
            format!("{:x}", Sha256::digest(source.as_bytes())),
            digest,
            "{name} differs from the pinned TypeScript 5.9.3 checker"
        );
        fs::write(Path::new(&out).join(name), source).unwrap();
    }
}

fn main() {
    println!("cargo:rerun-if-env-changed=V8_FROM_SOURCE");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        assert!(
            env::var_os("V8_FROM_SOURCE").is_none(),
            "Linux must use upstream V8 prebuilt archives, never a source build"
        );
    }
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        assert!(
            env::var_os("CARGO_FEATURE_MACOS_SANDBOX").is_some(),
            "macOS builds require --features macos-sandbox and the pinned S1 archive/bindings"
        );
    }
    embed_checker();
}

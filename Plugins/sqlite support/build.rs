use std::{env, path::Path};

fn main() {
    let sqlite_dir = "sqlite-amalgamation-3530400";
    let bundled = format!("{sqlite_dir}/sqlite3.c");
    let sqlcipher = env::var("SQLCIPHER_AMALGAMATION").ok();
    let use_sqlcipher = env::var_os("CARGO_FEATURE_SQLCIPHER").is_some();

    let source = if use_sqlcipher {
        sqlcipher.unwrap_or_else(|| panic!(
            "feature `sqlcipher` requires SQLCIPHER_AMALGAMATION to point to a SQLCipher sqlite3.c; stock SQLite has no encryption support"
        ))
    } else {
        bundled
    };
    println!("cargo:rerun-if-changed={source}");
    println!("cargo:rerun-if-env-changed=SQLCIPHER_AMALGAMATION");
    println!("cargo:rerun-if-changed={sqlite_dir}/sqlite3.h");
    println!("cargo:rerun-if-changed={sqlite_dir}/sqlite3ext.h");

    if !Path::new(&source).is_file() {
        panic!("SQLite source not found at {source}");
    }
    let include_dir = Path::new(&source).parent().unwrap_or(Path::new(sqlite_dir));
    let mut build = cc::Build::new();
    build.file(&source).include(include_dir)
        .define("SQLITE_OMIT_LOAD_EXTENSION", "1")
        .define("SQLITE_THREADSAFE", "1")
        .warnings(false);
    if use_sqlcipher {
        build.define("SQLITE_HAS_CODEC", "1");
    }
    build.compile("sqlite3");
}

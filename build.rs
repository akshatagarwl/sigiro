use std::env;

/// `CARGO_CFG_TARGET_OS` is Cargo's documented interface to a build script, not
/// application configuration, so the typed-env indirection `clippy.toml` requires
/// elsewhere does not apply: this variable is set by Cargo for this process and
/// is unreadable from the built binary.
#[allow(clippy::disallowed_methods)]
fn main() {
    println!("cargo:rerun-if-env-changed=SIGIRO_BUILD_COMMIT");
    let version = env::var("CARGO_PKG_VERSION").unwrap_or_default();
    let long = match env::var("SIGIRO_BUILD_COMMIT") {
        Ok(commit) if !commit.trim().is_empty() => format!("{version} ({})", commit.trim()),
        _ => version,
    };
    println!("cargo:rustc-env=SIGIRO_VERSION={long}");

    dashboard();
    docs();

    match env::var("CARGO_CFG_TARGET_OS").as_deref() {
        Ok("linux") => {
            println!("cargo:rustc-link-arg=-lstdc++");

            println!("cargo:rustc-link-arg=-lc");
        }
        Ok("macos") => {
            println!("cargo:rustc-link-arg=-lc++");

            for framework in ["CoreFoundation", "Security", "SystemConfiguration"] {
                println!("cargo:rustc-link-arg=-framework");
                println!("cargo:rustc-link-arg={framework}");
            }
        }
        _ => {}
    }
}

/// `src/dashboard.rs` embeds `dashboard/dist/dashboard`, the dashboard's static
/// export. Release builds set `SIGIRO_REQUIRE_DASHBOARD=1` so a binary cannot
/// ship without its UI; other builds embed whatever is there, or nothing.
#[allow(clippy::disallowed_methods)]
fn dashboard() {
    let export = std::path::Path::new("dashboard/dist/dashboard");
    println!("cargo:rerun-if-env-changed=SIGIRO_REQUIRE_DASHBOARD");

    if std::fs::create_dir_all("dashboard/dist").is_ok() {
        println!("cargo:rerun-if-changed=dashboard/dist");
    }
    let required = env::var("SIGIRO_REQUIRE_DASHBOARD").is_ok_and(|v| v == "1");
    if required && !export.join("index.html").is_file() {
        panic!(
            "SIGIRO_REQUIRE_DASHBOARD=1 but dashboard/dist/dashboard/index.html is missing. \
             Build the complete binary with `nix build`; for local assets, run \
             `pnpm -C dashboard install --frozen-lockfile && pnpm -C dashboard run build`."
        );
    }
}

/// `src/docs.rs` embeds `www/dist-binary`, the docs' static export
/// (`scripts/build-docs-export.sh`). Release builds set `SIGIRO_REQUIRE_DOCS=1`
/// so a binary cannot ship without its manual; other builds embed whatever is
/// there, or nothing.
#[allow(clippy::disallowed_methods)]
fn docs() {
    let export = std::path::Path::new("www/dist-binary");
    println!("cargo:rerun-if-env-changed=SIGIRO_REQUIRE_DOCS");

    if std::fs::create_dir_all(export).is_ok() {
        println!("cargo:rerun-if-changed=www/dist-binary");
    }

    let snapshot = std::path::Path::new("www/dist-mcp");
    if std::fs::create_dir_all(snapshot).is_ok() {
        println!("cargo:rerun-if-changed=www/dist-mcp");
    }
    let required = env::var("SIGIRO_REQUIRE_DOCS").is_ok_and(|v| v == "1");
    for file in [export.join("index.html"), snapshot.join("mcp-data.json.gz")] {
        if required && !file.is_file() {
            panic!(
                "SIGIRO_REQUIRE_DOCS=1 but {} is missing. \
                 Build the complete binary with `nix build`; for local assets, run \
                 `pnpm -C www install --frozen-lockfile && scripts/build-docs-export.sh`.",
                file.display()
            );
        }
    }
}

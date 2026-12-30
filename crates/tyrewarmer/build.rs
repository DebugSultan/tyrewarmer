//! Icons and manifest of the program for Windows, and the loader of WebView2 that goes inside of it.

fn main() {
    println!("cargo:rerun-if-changed=assets");
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_WINDOWS").is_err() {
        return;
    }
    let version = |part: &str| format!("{part}={}", std::env::var(format!("CARGO_PKG_VERSION_{part}")).unwrap());
    embed_resource::compile("assets/app.rc", ["MAJOR", "MINOR", "PATCH"].map(version)).manifest_required().unwrap();

    // It comes with the crate that has the interfaces, so that the two always go together.
    let folder = match std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("aarch64") => "arm64",
        _ => "x64",
    };
    let out = std::process::Command::new(std::env::var("CARGO").unwrap()).args(["metadata", "--format-version=1", "--offline", "--filter-platform"]).arg(std::env::var("TARGET").unwrap()).output().unwrap();
    let all: serde_json::Value = serde_json::from_slice(&out.stdout).expect("cargo metadata");
    let sys = all["packages"].as_array().unwrap().iter().find(|p| p["name"] == "webview2-com-sys").expect("webview2-com-sys is a dependency");
    let loader = std::path::Path::new(sys["manifest_path"].as_str().unwrap()).with_file_name(folder).join("WebView2Loader.dll");
    assert!(loader.exists(), "{} is missing", loader.display());
    println!("cargo:rustc-env=WEBVIEW2_LOADER={}", loader.display());
}

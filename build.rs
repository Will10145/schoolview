use std::{env, fs, path::PathBuf, process::Command};

fn main() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }

    let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("missing project root"));
    let package = root.join("macos/sparkle-bridge");
    let scratch = root.join("target/sparkle-build");
    let build = Command::new("swift")
        .args([
            "build",
            "--package-path",
            package.to_str().expect("invalid package path"),
            "--scratch-path",
            scratch.to_str().expect("invalid build path"),
            "--configuration",
            "release",
        ])
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "safe.bareRepository")
        .env("GIT_CONFIG_VALUE_0", "all")
        .output()
        .expect("Could not run Swift Package Manager to build Sparkle");
    if !build.status.success() {
        panic!(
            "Could not build the Sparkle updater bridge:\n{}",
            String::from_utf8_lossy(&build.stderr)
        );
    }

    let bin_path = Command::new("swift")
        .args([
            "build",
            "--package-path",
            package.to_str().expect("invalid package path"),
            "--scratch-path",
            scratch.to_str().expect("invalid build path"),
            "--configuration",
            "release",
            "--show-bin-path",
        ])
        .output()
        .expect("Could not locate the Sparkle updater bridge");
    if !bin_path.status.success() {
        panic!(
            "Could not locate the Sparkle updater bridge:\n{}",
            String::from_utf8_lossy(&bin_path.stderr)
        );
    }
    let bin_path = String::from_utf8(bin_path.stdout)
        .expect("Swift Package Manager returned a non-UTF-8 build path");
    let bin_path = bin_path.trim();

    let framework_directory = root.join("target/Frameworks");
    fs::create_dir_all(&framework_directory)
        .expect("Could not create the local framework directory");
    fs::copy(
        PathBuf::from(bin_path).join("libSchoolviewSparkleBridge.dylib"),
        framework_directory.join("libSchoolviewSparkleBridge.dylib"),
    )
    .expect("Could not stage the Sparkle updater bridge");
    let copied_framework = Command::new("ditto")
        .arg(PathBuf::from(bin_path).join("Sparkle.framework"))
        .arg(framework_directory.join("Sparkle.framework"))
        .status()
        .expect("Could not stage Sparkle.framework");
    if !copied_framework.success() {
        panic!("Could not stage Sparkle.framework");
    }

    println!("cargo:rustc-link-search=native={bin_path}");
    println!("cargo:rustc-link-lib=dylib=SchoolviewSparkleBridge");
    println!("cargo:rustc-link-arg=-Wl,-rpath,@executable_path/../Frameworks");
    println!("cargo:rustc-link-arg=-Wl,-rpath,{bin_path}");
    println!("cargo:rerun-if-changed=macos/sparkle-bridge/Package.swift");
    println!("cargo:rerun-if-changed=macos/sparkle-bridge/Sources");
}

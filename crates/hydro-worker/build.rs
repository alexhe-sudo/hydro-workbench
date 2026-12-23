use serde_json::Value;
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

fn locate(name: &str) -> Option<PathBuf> {
    env::split_paths(&env::var_os("PATH")?)
        .map(|d| d.join(name))
        .find(|p| p.is_file())
}

fn cmake() -> PathBuf {
    if let Some(p) = env::var_os("CMAKE").filter(|p| !p.is_empty()) {
        return p.into();
    }
    if let Some(p) = locate("cmake.exe") {
        return p;
    }
    let vswhere = locate("vswhere.exe").unwrap_or_else(|| {
        PathBuf::from(env::var_os("ProgramFiles(x86)").expect("ProgramFiles(x86)"))
            .join("Microsoft Visual Studio/Installer/vswhere.exe")
    });
    let paths = run(Command::new(vswhere).args([
        "-products",
        "*",
        "-version",
        "[16.0,18.0)",
        "-property",
        "installationPath",
        "-utf8",
    ]));
    paths
        .lines()
        .map(|p| {
            PathBuf::from(p.trim())
                .join("Common7/IDE/CommonExtensions/Microsoft/CMake/CMake/bin/cmake.exe")
        })
        .find(|p| p.is_file())
        .expect("Install CMake (VS 2019/2022 C++ tools) or set CMAKE")
}

fn run(cmd: &mut Command) -> String {
    let out = cmd.output().unwrap_or_else(|e| panic!("{cmd:?}: {e}"));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{cmd:?}\n{stdout}\n{stderr}");
    eprint!("{stderr}");
    eprint!("{stdout}");
    stdout.into_owned()
}

fn main() {
    assert_eq!(
        env::var("TARGET").unwrap(),
        "x86_64-pc-windows-msvc",
        "Native worker requires Windows x64 MSVC"
    );
    assert!(
        !env::var("CARGO_CFG_TARGET_FEATURE")
            .unwrap_or_default()
            .split(',')
            .any(|s| s == "crt-static"),
        "Native worker uses /MD"
    );
    for name in ["PATH", "CMAKE", "CMAKE_GENERATOR"] {
        println!("cargo:rerun-if-env-changed={name}");
    }
    build("epanet", "EP", ["epanet2", "epanet-output"]);
    build("swmm", "SWMM", ["swmm5", "swmm-output"]);
}

fn build(engine: &str, prefix: &str, targets: [&str; 2]) {
    let native = Path::new("../../native").join(engine);
    println!("cargo:rerun-if-changed={}", native.display());
    let manifest: Value =
        serde_json::from_slice(&fs::read(native.join("build-manifest.json")).unwrap()).unwrap();
    let options = &manifest["build_options"];
    let patches = manifest["patches"].as_array().unwrap();
    let root = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join(engine);
    let src = root.join("src");
    let build = root.join("build");
    let cmake = cmake();

    // Stage only listed inputs. Neither CMake's globs nor its generated headers
    // can pick up local changes in the vendor tree or stale files from a prior build.
    if src.exists() {
        fs::remove_dir_all(&src).unwrap();
    }
    let mut files = Vec::new();
    for (name, hash) in manifest["source_sha256"].as_object().unwrap() {
        let dest = src.join(name);
        fs::create_dir_all(dest.parent().unwrap()).unwrap();
        fs::copy(native.join("upstream").join(name), &dest).unwrap();
        files.push((dest, hash));
    }
    for p in patches {
        files.push((
            env::current_dir()
                .unwrap()
                .join(&native)
                .join(p["file"].as_str().unwrap()),
            &p["sha256"],
        ));
    }
    let sums = run(Command::new(&cmake)
        .args(["-E", "sha256sum"])
        .args(files.iter().map(|(f, _)| f)));
    assert_eq!(sums.lines().count(), files.len());
    for ((path, hash), line) in files.iter().zip(sums.lines()) {
        assert_eq!(
            line.split_whitespace().next(),
            hash.as_str(),
            "SHA-256 mismatch: {}",
            path.display()
        );
    }
    for (patch, _) in &files[files.len() - patches.len()..] {
        run(Command::new("git")
            .current_dir(&src)
            .env("GIT_CEILING_DIRECTORIES", &root)
            .args(["apply", "--no-index", "--whitespace=nowarn"])
            .arg(patch));
    }
    let mut config = Command::new(&cmake);
    config
        .arg("-S")
        .arg(&src)
        .arg("-B")
        .arg(&build)
        .args(["-A", options["arch"].as_str().unwrap()]);
    for key in [
        "BUILD_SHARED_LIBS",
        "BUILD_TESTS",
        "BUILD_CLI",
        "BUILD_PY_LIB",
        "BUILD_COVERAGE",
        "CMAKE_MSVC_RUNTIME_LIBRARY",
    ] {
        if let Some(value) = options[key].as_str() {
            config.arg(format!("-D{key}={value}"));
        }
    }
    run(&mut config);
    let profile = options["configuration"].as_str().unwrap();
    run(Command::new(&cmake)
        .arg("--build")
        .arg(&build)
        .args(["--config", profile, "--target", targets[0], targets[1]]));
    let lib = build.join("lib").join(profile);
    println!("cargo:rustc-link-search=native={}", lib.display());
    for name in targets {
        assert!(lib.join(format!("{name}.lib")).is_file());
        println!("cargo:rustc-link-lib=static={name}");
    }
    let compiler = fs::read_to_string(build.join("compiler.txt")).unwrap();
    assert!(compiler.starts_with("MSVC "));
    println!("cargo:rustc-env={prefix}_COMPILER={compiler}");
    println!("cargo:rustc-env={prefix}_OPTIONS={options}");
    println!(
        "cargo:rustc-env={prefix}_TAG={}",
        manifest["tag"].as_str().unwrap()
    );
    println!(
        "cargo:rustc-env={prefix}_COMMIT={}",
        manifest["commit"].as_str().unwrap()
    );
}

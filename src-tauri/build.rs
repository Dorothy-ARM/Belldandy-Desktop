use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=icons/icon.ico");
    println!("cargo:rerun-if-changed=icons/32x32.png");
    println!("cargo:rerun-if-changed=icons/icon.png");
    build_verdandi();
    if env::var("CARGO_CFG_TARGET_OS").unwrap() == "macos" {
        build_swift();
    }
    tauri_build::build();
    // tauri-build 2.7 links its Common Controls v6 manifest only into binaries.
    // Expose the generated resource to the Windows GNU lib test harness too.
    if env::var("TARGET").unwrap().ends_with("-windows-gnu") {
        println!("cargo:rustc-link-search=native={}", env::var("OUT_DIR").unwrap());
    }
}

fn build_verdandi() {
    let root = PathBuf::from("third_party/verdandi");
    let include = root.join("include");
    let src = root.join("src");
    println!("cargo:rerun-if-changed={}", root.display());

    let target = env::var("TARGET").unwrap_or_default();
    let arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let is_msvc = target.contains("msvc");

    let mut base = cc::Build::new();
    base.cpp(true)
        .include(&include)
        .include(&src)
        .file(src.join("pack.cpp"))
        .file(src.join("fbank.cpp"))
        .file(src.join("zipformer2.cpp"))
        .file(src.join("ctc_align.cpp"))
        .file(src.join("verdandi_api.cpp"))
        .file(src.join("kernels/gemm_scalar.cpp"))
        .warnings(false);

    if arch == "aarch64" {
        base.file(src.join("kernels/gemm_arm64_neon.cpp"));
    }

    if is_msvc {
        base.opt_level(2).flag("/std:c++20").flag("/EHsc").flag("/utf-8");
    } else {
        base.opt_level(3)
            .flag("-std=c++20")
            .flag("-fno-math-errno");
    }
    base.compile("verdandi");

    // Strictly isolate AVX2+FMA into its own translation unit so non-AVX2 x86_64 CPUs
    // never execute AVX2 instructions before runtime CPUID dispatch in gemm_scalar.cpp.
    if arch == "x86_64" {
        let mut avx2 = cc::Build::new();
        avx2.cpp(true)
            .include(&include)
            .include(&src)
            .file(src.join("kernels/gemm_x86_avx2.cpp"))
            .warnings(false);
        if is_msvc {
            avx2.opt_level(2).flag("/std:c++20").flag("/EHsc").flag("/utf-8").flag("/arch:AVX2");
        } else {
            avx2.opt_level(3)
                .flag("-std=c++20")
                .flag("-fno-math-errno")
                .flag("-mavx2")
                .flag("-mfma");
        }
        avx2.compile("verdandi_avx2");
    }
}

fn build_swift() {
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    let arch = match env::var("CARGO_CFG_TARGET_ARCH").unwrap().as_str() {
        "aarch64" => "arm64",
        arch => arch,
    }
    .to_string();
    let deployment = env::var("MACOSX_DEPLOYMENT_TARGET").unwrap_or("15.0".into());
    let target = format!("{arch}-apple-macosx{deployment}");
    let status = Command::new("xcrun")
        .args([
            "swiftc",
            "-emit-library",
            "-static",
            "-parse-as-library",
            "-O",
        ])
        .args(["-module-name", "HoshiSpeech", "-swift-version", "5"])
        .args(["-target", &target])
        .arg("-o")
        .arg(out.join("libhoshispeech.a"))
        .args(
            fs::read_dir("swift")
                .unwrap()
                .map(|entry| entry.unwrap().path()),
        )
        .status()
        .unwrap();
    assert!(status.success());

    let info = Command::new("xcrun")
        .args(["swiftc", "-print-target-info", "-target", &target])
        .output()
        .unwrap();
    let info: serde_json::Value = serde_json::from_slice(&info.stdout).unwrap();
    for path in info["paths"]["runtimeLibraryPaths"].as_array().unwrap() {
        println!("cargo:rustc-link-search=native={}", path.as_str().unwrap());
    }
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-lib=static=hoshispeech");
    println!("cargo:rustc-link-arg=-Wl,-rpath,/usr/lib/swift");
    println!("cargo:rerun-if-changed=swift");
}

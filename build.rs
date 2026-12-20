/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
use cargo_license::{get_dependencies_from_cargo_lock, GetDependenciesOpt};
use std::fmt::Write;
use std::path::{Path, PathBuf};

fn rerun_if_changed(path: &Path) {
    println!("cargo:rerun-if-changed={}", path.to_str().unwrap());
}

fn link_ios_aot(package_root: &Path) {
    const LIST: &str = "TOUCHHLE_AOT_LINK_INPUTS";
    println!("cargo:rerun-if-env-changed={LIST}");
    let list_path = PathBuf::from(std::env::var_os(LIST).expect("build the local device-aot stage"));
    rerun_if_changed(&list_path);

    let include = package_root.join("tools/ios-ci/guest_aot");
    let abi = package_root.join("src/cpu");
    rerun_if_changed(&include.join("native.h"));
    rerun_if_changed(&abi.join("aot_abi.h"));
    let mut compile = cc::Build::new();
    compile
        .include(include)
        .include(abi)
        .opt_level(2)
        .flag("-ffreestanding")
        .flag("-ffp-contract=off")
        .flag("-fno-fast-math");
    for name in std::fs::read_to_string(&list_path)
        .expect("cannot read AOT source list")
        .lines()
    {
        let source = Path::new(name);
        assert!(source.is_absolute() && source.is_file());
        rerun_if_changed(source);
        match source.extension().and_then(|extension| extension.to_str()) {
            Some("c") => compile.file(source),
            Some("o") => compile.object(source),
            _ => panic!("AOT link input must be a C source or an ARM64 object"),
        };
    }
    compile.compile("touchhle_ds_static_aot");
}

pub fn main() {
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let package_root = Path::new(env!("CARGO_MANIFEST_DIR"));
    rerun_if_changed(&package_root.join("src/gles/ds_ahb_bridge.c"));

    if std::env::var_os("CARGO_FEATURE_CPU_AOT_STRICT").is_some() {
        assert_eq!(
            std::env::var("TARGET").as_deref(),
            Ok("aarch64-apple-ios"),
            "strict iOS AOT requires the arm64 device target"
        );
        assert!(
            std::env::var_os("CARGO_FEATURE_CPU_INTERPRETER").is_none()
                && std::env::var_os("CARGO_FEATURE_CPU_DYNARMIC").is_none(),
            "strict iOS AOT cannot link a fallback CPU backend"
        );
        link_ios_aot(package_root);
    }


    // Generate a list of dependencies with license and author information.
    // This is used in license.rs

    let deps = get_dependencies_from_cargo_lock(
        Default::default(),
        GetDependenciesOpt {
            // The goal is to get a list of dependencies which are used in the
            // final binary, so we can comply with license terms for binary
            // distribution. Therefore, dev- and build-time dependencies don't
            // matter.
            avoid_dev_deps: true,
            avoid_build_deps: true,
            direct_deps_only: false,
            root_only: false,
        },
    )
    .unwrap();
    let mut deps_string = String::new();
    for dep in deps {
        // Exclude internal packages, they all use the same license and are
        // handled specially.
        if dep.name.starts_with("touchHLE") {
            continue;
        }

        write!(&mut deps_string, "- {} version {}", dep.name, dep.version).unwrap();
        if let Some(authors) = dep.authors {
            let authors: Vec<&str> = authors.split('|').collect();
            write!(&mut deps_string, " by {}", authors.join(", ")).unwrap();
        } else {
            write!(&mut deps_string, " (author unspecified)").unwrap();
        }
        if let Some(license) = dep.license {
            write!(&mut deps_string, ", licensed under {license}").unwrap();
        } else {
            panic!("Dependency {} has an unspecified license!", dep.name);
        }
        writeln!(&mut deps_string).unwrap();
    }

    std::fs::write(out_dir.join("rust_dependencies.txt"), deps_string).unwrap();

    rerun_if_changed(&package_root.join("Cargo.lock"));

    // Summarise the licensing of Dynarmic

    let dynarmic_readme_path = package_root.join("vendor/dynarmic/README.md");
    let dynarmic_readme = std::fs::read_to_string(&dynarmic_readme_path).unwrap();
    rerun_if_changed(&dynarmic_readme_path);
    let dynarmic_license_path = package_root.join("vendor/dynarmic/LICENSE.txt");
    let dynarmic_license = std::fs::read_to_string(&dynarmic_license_path).unwrap();
    rerun_if_changed(&dynarmic_license_path);

    // Attempt to support Windows where git autocrlf may confuse things.
    let dynarmic_readme = dynarmic_readme.replace("\r\n", "\n");
    let (_, dynarmic_legal) = dynarmic_readme.split_once("\nLegal\n-----\n").unwrap();
    // Strip out the code block start and end lines. They're visual noise when
    // displayed in ASCII and there's one of these that ends up as its own page
    // in the license text viewer!
    let dynarmic_legal = dynarmic_legal.replace("\n```\n", "\n");
    let dynarmic_license_oneline =
        "dynarmic is under a 0BSD license. See LICENSE.txt for more details.";
    assert!(dynarmic_legal.contains(dynarmic_license_oneline));
    let dynarmic_summary = dynarmic_legal.replace(dynarmic_license_oneline, &dynarmic_license);
    std::fs::write(out_dir.join("dynarmic_license.txt"), dynarmic_summary).unwrap();

    if std::env::var("CARGO_CFG_TARGET_OS").unwrap() == "ios" {
        println!("cargo:rustc-link-lib=framework=UniformTypeIdentifiers");
        println!("cargo:rustc-link-lib=framework=WebKit");
        cc::Build::new().file("src/ios_sdl_bridge.c").file("src/ios_landing_bridge.m").file("src/ios_text_bridge.m").file("src/ios_display_bridge.m").file("src/ios_audio_bridge.m").include("vendor/rust-sdl2/sdl2-sys/SDL/include").compile("touchhle_ios_sdl_bridge");
        println!("cargo:rustc-link-lib=framework=AVFoundation");
        rerun_if_changed(&package_root.join("src/ios_audio_bridge.m"));
        rerun_if_changed(&package_root.join("src/ios_sdl_bridge.c"));
        rerun_if_changed(&package_root.join("src/ios_landing_bridge.m"));
        rerun_if_changed(&package_root.join("src/ios_text_bridge.m"));
        rerun_if_changed(&package_root.join("src/ios_display_bridge.m"));
        rerun_if_changed(&package_root.join("src/ios_display_bridge.h"));
        if std::env::var_os("CARGO_FEATURE_IOS_PERF_3X").is_some() {
            println!("cargo:rustc-link-lib=framework=CoreVideo");
            let surface_bridge = "src/ios_surface_present.m";
            cc::Build::new()
                .file(surface_bridge)
                .compile("touchhle_ios_surface_present");
            rerun_if_changed(&package_root.join(surface_bridge));

            let skin_kernel = "src/cpu/dynarmic_wrapper/skin_math.cpp";
            let filter_kernel = "src/ios_aot_filter.cpp";
            cc::Build::new()
                .cpp(true)
                .cpp_link_stdlib(None)
                .opt_level(3)
                .flag("-ffp-contract=off")
                .flag("-fno-fast-math")
                .file(skin_kernel)
                .file(filter_kernel)
                .compile("touchhle_ios_native_kernels");
            rerun_if_changed(&package_root.join(skin_kernel));
            rerun_if_changed(&package_root.join(filter_kernel));
        }
    }

    // libc++_shared.so has to be copied into the APK. See README of cargo-ndk.
    if std::env::var("CARGO_CFG_TARGET_OS").unwrap() == "android" {
        cc::Build::new()
            .file("src/gles/ds_ahb_bridge.c")
            .file("src/gles/ds_ahb_vulkan_probe.c")
            .flag("-std=c11")
            .env("ANDROID_PLATFORM", "26")
            .compile("ds_ahb_bridge");
        println!("cargo:rustc-link-lib=android");
        println!("cargo:rustc-link-lib=EGL");
        println!("cargo:rustc-link-lib=GLESv2");

        println!("cargo:rustc-link-lib=c++_shared");
        let sysroot_libs_path =
            PathBuf::from(std::env::var_os("CARGO_NDK_SYSROOT_LIBS_PATH").unwrap());
        let lib_path = sysroot_libs_path.join("libc++_shared.so");
        std::fs::copy(
            lib_path,
            // cargo-ndk as invoked by cargo-ndk-android-gradle actually
            // copies from the target directory, using this hacky path
            // concatenation approach. :(
            package_root
                .join("target")
                .join(std::env::var("TARGET").unwrap())
                .join(std::env::var("PROFILE").unwrap())
                .join("libc++_shared.so"),
        )
        .unwrap();
    }

    if std::env::var("CARGO_CFG_TARGET_OS").unwrap() == "windows" {
        // Rust removed link to advapi32 here https://github.com/rust-lang/rust/pull/138233
        // but sdl2 still depends on it
        println!("cargo::rustc-link-lib=advapi32")
    }
}

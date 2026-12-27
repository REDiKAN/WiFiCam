//! `cargo xtask linux|windows` встраивает в программу FFmpeg, APK и DLL виртуальной камеры.
//! Обычный `cargo build` обходится без них: FFmpeg загружается из системы, файлы ищутся рядом.

use std::env::{var, var_os};

fn main() {
    println!("cargo::rustc-check-cfg=cfg(static_ffmpeg, embed_apk, embed_vcam)");

    println!("cargo::rerun-if-env-changed=WIFICAM_FFMPEG_LIB");
    if let Some(dir) = var_os("WIFICAM_FFMPEG_LIB") {
        println!("cargo::rustc-cfg=static_ffmpeg");
        println!("cargo::rustc-link-search=native={}", dir.display());
        println!("cargo::rerun-if-changed={}", dir.display());
        for lib in ["avcodec", "avutil", "dav1d"] {
            println!("cargo::rustc-link-lib=static={lib}");
        }
        if var("CARGO_CFG_WINDOWS").is_ok() {
            println!("cargo::rustc-link-lib=bcrypt");
        } else {
            println!("cargo::rustc-link-lib=m");
        }
    }

    for (name, cfg) in [("WIFICAM_APK", "embed_apk"), ("WIFICAM_VCAM", "embed_vcam")] {
        println!("cargo::rerun-if-env-changed={name}");
        if let Some(file) = var_os(name) {
            println!("cargo::rustc-cfg={cfg}");
            println!("cargo::rustc-env={name}_FILE={}", file.display());
            println!("cargo::rerun-if-changed={}", file.display());
        }
    }
}

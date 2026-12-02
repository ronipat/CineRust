use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=assets/cinerust.rc");
    println!("cargo:rerun-if-changed=assets/cinerust.manifest");
    println!("cargo:rerun-if-changed=assets/app_icon.ico");
    println!("cargo:rerun-if-changed=assets/app_icon.png");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let rc_path = manifest_dir.join("assets").join("cinerust.rc");
    let assets_dir = manifest_dir.join("assets");

    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_env == "gnu" {
        let out_obj = out_dir.join("cinerust_res.o");
        let windres_candidates = ["windres", "x86_64-w64-mingw32-windres", "llvm-windres"];
        let mut compiled = false;
        for tool in windres_candidates {
            if let Ok(status) = Command::new(tool)
                .arg("-I")
                .arg(&assets_dir)
                .arg("-i")
                .arg(&rc_path)
                .arg("-o")
                .arg(&out_obj)
                .arg("-O")
                .arg("coff")
                .status()
            {
                if status.success() {
                    println!("cargo:rustc-link-arg={}", out_obj.display());
                    compiled = true;
                    break;
                }
            }
        }
        if !compiled {
            println!("cargo:warning=Could not run windres to embed Windows app_icon.ico into executable");
        }
    } else if target_env == "msvc" {
        let out_res = out_dir.join("cinerust.res");
        if let Ok(status) = Command::new("rc")
            .arg("/nologo")
            .arg("/I")
            .arg(&assets_dir)
            .arg("/fo")
            .arg(&out_res)
            .arg(&rc_path)
            .status()
        {
            if status.success() {
                println!("cargo:rustc-link-arg={}", out_res.display());
            }
        }
    }
}

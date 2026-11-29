//! Embeds two things in spacezip.exe:
//! 1. the shell DLL for the Windows 11 context menu, when the environment
//!    variable SPACEZIP_SHELL_DLL points to a built one (installer/build-setup.ps1
//!    does that); otherwise an empty file, and the installer skips that menu;
//! 2. the program icon (Windows targets only).

use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-env-changed=SPACEZIP_SHELL_DLL");
    println!("cargo:rerun-if-changed=assets/spacezip.ico");
    println!("cargo:rerun-if-changed=assets/spacezip.rc");
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("spacezip_shell.dll");
    match std::env::var_os("SPACEZIP_SHELL_DLL") {
        Some(dll) => {
            println!("cargo:rerun-if-changed={}", PathBuf::from(&dll).display());
            std::fs::copy(&dll, &out).expect("SPACEZIP_SHELL_DLL kan niet gelezen worden");
        }
        None => std::fs::write(&out, []).unwrap(),
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_resource::compile("assets/spacezip.rc", embed_resource::NONE)
            .manifest_optional()
            .unwrap();
    }
}

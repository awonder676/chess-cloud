use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=talon.rc");
    println!("cargo:rerun-if-changed=talon.manifest");
    println!("cargo:rerun-if-changed=../../web/talon.ico");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let res_file = out_dir.join("talon.res");

    // Find Windows SDK rc.exe
    let rc_candidates = [
        "rc.exe".to_string(),
        r"C:\Program Files (x86)\Windows Kits\10\bin\10.0.26100.0\x64\rc.exe".to_string(),
        r"C:\Program Files (x86)\Windows Kits\10\bin\10.0.22621.0\x64\rc.exe".to_string(),
        r"C:\Program Files (x86)\Windows Kits\10\bin\10.0.22000.0\x64\rc.exe".to_string(),
    ];

    for rc in rc_candidates {
        if let Ok(status) = Command::new(&rc)
            .args(["/nologo", "/fo", res_file.to_str().unwrap(), "talon.rc"])
            .status()
        {
            if status.success() {
                println!("cargo:rustc-link-arg={}", res_file.display());
                return;
            }
        }
    }
}

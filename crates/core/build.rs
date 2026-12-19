// Builds the Windows-side token helper with mingw; without it the binary still builds but `bnet-client login` reports why it can't work.
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=helper/bnet-token.c");
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("bnet-token.exe");
    let ok = Command::new("x86_64-w64-mingw32-gcc")
        .args(["-O2", "-s", "-o"])
        .arg(&out)
        .arg("helper/bnet-token.c")
        .args(["-lcrypt32", "-ladvapi32"])
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !ok {
        println!("cargo:warning=x86_64-w64-mingw32-gcc not found or failed: bnet-client login will be unavailable");
        std::fs::write(&out, b"").unwrap();
    }
}

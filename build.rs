use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-env-changed=BRO_LIB_DIR");
    println!("cargo:rerun-if-changed=build.rs");

    let dir = match std::env::var_os("BRO_LIB_DIR") {
        Some(dir) => PathBuf::from(dir),
        None => {
            let home = std::env::var_os("HOME").expect("HOME is not set");
            PathBuf::from(home).join(".local/share/bro/lib")
        }
    };

    if !dir.join("libvosk.so").exists() {
        panic!(
            "libvosk.so not found in {}; run scripts/fetch-deps.sh",
            dir.display()
        );
    }

    println!("cargo:rustc-link-search=native={}", dir.display());
    println!("cargo:rustc-link-arg=-Wl,-rpath,{}", dir.display());
}

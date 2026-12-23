//! Puts the icon into the program. icon.res is made from icon.rc and icon.ico with the Windows SDK: rc /fo icon.res icon.rc
fn main() {
    println!("cargo:rerun-if-changed=assets/icon.res");
    println!("cargo:rustc-link-arg-bins={}/assets/icon.res", std::env::var("CARGO_MANIFEST_DIR").unwrap());
}

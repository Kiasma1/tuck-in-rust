fn main() {
    println!("cargo:rerun-if-changed=assets/app.rc");
    println!("cargo:rerun-if-changed=assets/app-icon.ico");
    let numeric = concat!(
        env!("CARGO_PKG_VERSION_MAJOR"),
        ",",
        env!("CARGO_PKG_VERSION_MINOR"),
        ",",
        env!("CARGO_PKG_VERSION_PATCH"),
        ",0"
    );
    let rc = include_str!("assets/app.rc")
        .replace("@NUMERIC_VERSION@", numeric)
        .replace("@VERSION@", env!("CARGO_PKG_VERSION"));
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("tuck-in.rc");
    std::fs::write(&out, rc).expect("write version resource");
    embed_resource::compile(out, embed_resource::NONE)
        .manifest_required()
        .expect("Windows app icon and version");
}

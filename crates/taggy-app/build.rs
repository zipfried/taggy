fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=taggy.rc");
    println!("cargo:rerun-if-changed=../../assets/taggy.ico");

    #[cfg(target_os = "windows")]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_resource::compile("taggy.rc", embed_resource::NONE)
            .manifest_optional()
            .unwrap();
    }
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=taggy.rc");
    println!("cargo:rerun-if-changed=taggy.manifest");
    println!("cargo:rerun-if-changed=../../assets/taggy.ico");
    println!("cargo:rerun-if-env-changed=CARGO_PKG_VERSION");
    println!("cargo:rerun-if-env-changed=CARGO_PKG_VERSION_MAJOR");
    println!("cargo:rerun-if-env-changed=CARGO_PKG_VERSION_MINOR");
    println!("cargo:rerun-if-env-changed=CARGO_PKG_VERSION_PATCH");

    #[cfg(target_os = "windows")]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let major = std::env::var("CARGO_PKG_VERSION_MAJOR").unwrap_or_else(|_| "0".into());
        let minor = std::env::var("CARGO_PKG_VERSION_MINOR").unwrap_or_else(|_| "0".into());
        let patch = std::env::var("CARGO_PKG_VERSION_PATCH").unwrap_or_else(|_| "0".into());
        let version = std::env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".into());
        let macros = [
            format!("TAGGY_VER_MAJOR={major}"),
            format!("TAGGY_VER_MINOR={minor}"),
            format!("TAGGY_VER_PATCH={patch}"),
            format!("TAGGY_VER_STR_RAW={version}"),
        ];
        embed_resource::compile("taggy.rc", &macros)
            .manifest_optional()
            .unwrap();
    }
}

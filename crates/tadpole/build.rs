fn main() {
    // Clap's generated debug command builder exceeds MSVC's 1MiB default reserve.
    // Reserve virtual stack address space for the CLI only; DLL callers keep their own stacks.
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bin=tadpole=/STACK:8388608");
        // The JVM resolves its own boot image through ANSI Win32 calls.
        let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
        println!("cargo:rustc-link-arg-bin=tadpole=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg-bin=tadpole=/MANIFESTINPUT:{dir}/tadpole.manifest");
    }
}

fn main() {
    println!("cargo:rerun-if-changed=../manager/assets/logo.ico");
    println!("cargo:rerun-if-changed=manager.rc");
    embed_resource::compile("manager.rc", embed_resource::NONE)
        .manifest_optional()
        .unwrap();
}

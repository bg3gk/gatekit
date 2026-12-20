include!("lamp.rs");

fn main() -> std::io::Result<()> {
    println!("cargo:rerun-if-changed=lamp.rs");
    let output = std::env::var_os("OUT_DIR").unwrap();
    lamp::SERVICE.generate(std::path::Path::new(&output))
}

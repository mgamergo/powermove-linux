//! Build the pinned blue-noise tile once, outside the first frame's budget.
#[path = "src/dither/generate.rs"]
mod generate;

fn main() {
    println!("cargo:rerun-if-changed=src/dither/generate.rs");
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    let tile = generate::generate(libm::exp);
    std::fs::write(out.join("dither_tile.rs"), format!("{tile:?}")).unwrap();
}

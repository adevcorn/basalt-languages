fn main() {
    if std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() != Ok("wasm32") { return; }
    // tree-sitter-go compiles parser.c into libparser.a. lld for the wasm32
    // cdylib won't pull it in automatically; --whole-archive forces it.
    println!("cargo:rustc-link-arg=--whole-archive");
    println!("cargo:rustc-link-arg=-lparser");
    println!("cargo:rustc-link-arg=--no-whole-archive");
}

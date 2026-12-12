//! Compiles a C file for the HOST while the crate itself is built for an Apple target. With a global
//! `SDKROOT` pointing at the iPhone SDK, clang warns "using sysroot for 'iPhoneSimulator' but targeting
//! 'MacOSX'" here; rmp never sets SDKROOT, so the log must stay clean.

fn main() {
    let host = std::env::var("HOST").expect("HOST");
    cc::Build::new()
        .file("src/host.c")
        .target(&host)
        .host(&host)
        .cargo_metadata(false)
        .compile("hostc");
    println!("cargo:rerun-if-changed=src/host.c");
}

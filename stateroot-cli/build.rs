fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    // The Windows main thread also polls the stdio bridge. Reserve room for
    // debug dispatch and nested tool calls. Windows commits pages on demand.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
    {
        println!("cargo:rustc-link-arg-bin=stateroot=/STACK:8388608");
    }
}

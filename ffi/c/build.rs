//! Names the library, so that programs find it next to them and not where it
//! was built.

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    let argument = |argument: &str| println!("cargo::rustc-cdylib-link-arg=-Wl,{argument}");
    match std::env::var("CARGO_CFG_TARGET_OS").as_deref() {
        Ok("macos" | "ios") => argument("-install_name,@rpath/libkanade.dylib"),
        Ok("linux" | "android") => {
            argument("-soname,libkanade.so");
            // libcronet cannot be unloaded, and its callbacks are in here.
            argument("-z,nodelete");
        }
        _ => {}
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("android") {
        // Google Play demands it.
        argument("-z,max-page-size=16384");
    }
}

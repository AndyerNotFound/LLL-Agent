fn main() {
    println!("cargo:rerun-if-env-changed=TARGET");
    let target = std::env::var("TARGET").expect("Cargo supplies the build target");
    println!("cargo:rustc-env=LLL_AGENT_BUILD_TARGET={target}");
}

fn main() {
    if std::env::var_os("CARGO_FEATURE_MIGRATE").is_some() {
        println!("cargo:rerun-if-changed=migrations");
    } else {
        println!("cargo:rerun-if-changed=build.rs");
    }
}

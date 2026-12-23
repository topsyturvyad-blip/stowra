fn main() {
    // Recompile the embedded migrations when a file is added.
    println!("cargo:rerun-if-changed=migrations");
}

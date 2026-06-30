//! diskWiper binary entry point.
//!
//! All logic lives in the library crate so it can be unit- and integration-
//! tested; `main` is a thin shim that forwards the process exit code.

fn main() {
    let code = diskwiper::cli::main();
    std::process::exit(code);
}

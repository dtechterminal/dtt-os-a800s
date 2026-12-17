//! UniFFI's binding generator, pinned to the same uniffi version as the library
//! (`cargo run -p dtt-core --features bindgen --bin uniffi-bindgen -- generate ...`).

fn main() {
    uniffi::uniffi_bindgen_main()
}

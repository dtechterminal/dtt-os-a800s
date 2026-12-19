# API v1 test vectors

Language-neutral JSON vectors for the contract in [docs/API.md](../../docs/API.md). The Rust `core/` crate, which is shared by camweb and the app, must pass all of them.

**Status:** generated 18 Dec 2026; `cargo test -p dtt-core` checks every case (`core/tests/vectors.rs`). `pairing_qr.json` and the check code were added with UI-12 (API revision 1.1). On 19 Dec 2026 `gps_lines.json` changed: v1 converts columns 5 and 6 to degrees and km/h (API.md Q8) and has three A800S-shaped lines; the other files are unchanged.

## Regenerate and check

```sh
cargo run -p contract-vectors-gen               # rewrite contracts/vectors/*.json
cargo run -p contract-vectors-gen -- --check    # exit 1 if a file is out of date (use in CI)
cargo clippy -p contract-vectors-gen -- -D warnings
```

- The generator is the binary crate in [`gen/`](gen/), a member of the root workspace. It is reference tooling, not product code.
- It is deterministic: every key, nonce and payload is derived from a fixed label.
- Primitives:
  - SHA-256, HMAC and HKDF come from RustCrypto `sha2`, `hmac` and `hkdf`.
  - ChaCha20-Poly1305 comes from RustCrypto `chacha20poly1305`.
  - Ed25519 comes from `ed25519-dalek`.
- Before writing anything, it checks each primitive against published vectors: FIPS 180-2 (`abc`), RFC 4231 cases 1–4, 6 and 7 (HMAC-SHA256), RFC 5869 A.1 (HKDF), RFC 8439 §2.8.2 (AEAD), RFC 8032 TEST 1 (Ed25519), RFC 9285 §4.3 examples (its own Base45 encoder, independent of `core/`'s). So it cannot merely agree with itself.
- The JSON files are committed. Regenerate them and commit the result whenever the generator changes.

## Files

| File | Contents |
|---|---|
| `hmac.json` | Canonical path, query and string, signature and headers (`cases`); inputs that must be rejected (`reject_cases`); server checks such as a wrong signature or a body-hash mismatch (`verify_cases`) |
| `clip_names.json` | Clip-name parse cases with the v1 result and what Go camweb does today (`camweb_today`: `fileNameRe` match and `parseNameTime`), plus format cases |
| `gps_lines.json` | GPS log lines with the v1 result and the Go camweb `parseGPSFile` result today. v1 `heading` is column 5 / 100 (degrees) and `speed` column 6 × 36 / 1000 (cm/s to km/h, API.md Q8); `camweb_today` keeps the raw columns under the Go names. Compare floats with a tolerance of 1e-9 |
| `pairing.json` | Pairing key schedule from the SPAKE2 key on: HKDF outputs, confirmation tag, check code (`check_bytes_hex`, `check_code`), sealed bundle, and a tampered case |
| `pairing_qr.json` | QR payloads (`DTT1:` + Base45): valid payloads with their body and decoded fields (including the SPAKE2 password), payloads that must be rejected with their error code, and the RFC 9285 Base45 examples |
| `events.json` | Example messages on the events WebSocket |
| `incident_manifest.json` | Signed incident manifest with its file bytes, plus tampered file and manifest cases |

## Evidence

- `camweb_today` values reproduce `camweb/files.go` (`fileNameRe`, `parseNameTime`) and `camweb/gps.go` (`parseGPSFile`, `nmeaToDeg`), read from the source. They include the two lines from `TestGPSParse` in `camweb/camweb_test.go`.
- They were not checked by running Go, by owner decision: camweb moves to Rust, and the Go code is a reference only. The Go files were deleted on 18 Dec 2026 and are in commit `82f1a15`.
- GPS cases that would depend on Go-only float syntax (hex floats, `NaN`, `Inf`, underscores) are left out on purpose.
- Cross-check: a throwaway first version of the generator, in Python, was deleted when the owner chose Rust only. It used Python's standard-library SHA-256 and HMAC and its own textbook ChaCha20-Poly1305 and Ed25519. Its output was byte-identical to this generator's in every hash, signature and ciphertext. The only differences were float formatting, one corrected `body_utf8` field and one section reference.

## Limits

- The pairing vector starts at the SPAKE2 output key. The SPAKE2 messages themselves come from the `spake2` crate and are covered by its own tests.
- The device key in `incident_manifest.json` comes from a public label. Never use it outside tests.

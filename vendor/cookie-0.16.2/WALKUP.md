# Encrypted session cookie backport

The retained Actix session middleware requires cookie 0.16.2. The source and licenses here come from the crates.io package with SHA-256 `e859cd57d0710d9e06c381b550c06e76992472a8c6d527aecd2fc673dcc231fb`. The sole Rust change applies the upstream nonce generation fix for RUSTSEC-2026-0594. The encrypted cookie format and existing API stay compatible. [Upstream patch](https://github.com/rwf2/cookie-rs/commit/98de6032defb10ad5e49d83fa1a9bbed1873cbe4) · [RustSec advisory](https://rustsec.org/advisories/RUSTSEC-2026-0594.html)

When Actix session middleware supports a patched registry release, remove this override and rerun the private jar and Wiki session tests.

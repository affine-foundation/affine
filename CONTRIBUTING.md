# Contributing to Affine

## GitHub workflow

1. Use [GitHub Issues](https://github.com/affine-foundation/affine/issues) for bug reports
   and proposals. For bugs, include the commit, test command, platform, and
   relevant logs. For changes to a kernel interface or architecture rule, open
   an issue to discuss the proposed behavior before starting a large change.
2. Fork the repository and create a topic branch from `master`.
3. Open a [pull request](https://github.com/affine-foundation/affine/pulls) against
   `master`. Explain what changed and why, link any related issue, and list the
   checks you ran. Include the affected ABI or architecture documentation when
   the observable behavior changes.

Follow the [Code of Conduct](CODE_OF_CONDUCT.md). For suspected vulnerabilities,
use the private reporting instructions in the [security policy](SECURITY.md).

## Local checks

Use the Rust toolchain specified in `rust-toolchain.toml`. Choose checks for the
area you changed.

| Change | Local check |
| --- | --- |
| Architecture documentation | `cargo xtask doc --component architecture` (requires Sphinx) |
| IPL handoff and media | Run `cargo test --locked --workspace --all-features` in [affine-ipl](https://github.com/affine-foundation/affine-ipl) and exercise the packaged image on Hercules |
| ABI | Run `cargo test --locked` in the [affine-uf repository](https://github.com/affine-foundation/affine-uf) |
| Message catalog | `cargo xtask msg check` |
| Reference model | `cargo test --manifest-path tests/conformance/Cargo.toml` |
| Kernel or userspace behavior | `cargo xtask build --release`, then `cargo xtask test --cpus 4` with Hercules and its DASD utilities on PATH |

## Licensing

Code and code examples use [Apache 2.0](LICENSE). Project-authored prose and
illustrations under `docs/` use [CC BY 4.0](docs/LICENSE), subject to any
separately identified terms. Submit material you have permission to contribute
under the license that applies to it and preserve third-party attribution.

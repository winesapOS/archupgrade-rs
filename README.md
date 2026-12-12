# archupgrade-rs

Statically compiled, zero-runtime-dependency, declarative upgrade and profile-conversion engine for
Arch Linux and Arch-based distributions.

See [PLAN.md](PLAN.md) for the full specification and commit-by-commit implementation roadmap.

## Building a Static Binary

```bash
rustup target add x86_64-unknown-linux-musl
cargo build --release --target x86_64-unknown-linux-musl
```

Verify static linkage (zero dynamic dependencies and zero GLIBC symbols):

```bash
file target/x86_64-unknown-linux-musl/release/archupgrade
readelf -d target/x86_64-unknown-linux-musl/release/archupgrade
```

## License

GNU General Public License v3.0 — see [LICENSE](LICENSE).

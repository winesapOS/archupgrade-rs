# archupgrade-rs

Statically compiled, zero-runtime-dependency, declarative upgrade and profile-conversion engine for
Arch Linux and Arch-based distributions.

`archupgrade` replaces monolithic shell upgrade scripts with composable, verifiable, idempotent YAML
specifications that run reliably even across multi-year upgrade gaps with old `glibc`, expired TLS
root CAs, broken `libalpm.so`, or upstream Arch Linux News manual interventions.

## Key Capabilities

- **Zero runtime dependencies:** Statically linked `*-unknown-linux-musl` binary with embedded
  Mozilla TLS root CAs (`rustls` + `webpki-roots`), pure-Rust ALPM local DB reader, and pure-Rust
  `vercmp`.
- **Built-in `curl-static` and `crudini` replacements:** Exposed both as YAML actions and standalone
  CLI utilities (`archupgrade download` and `archupgrade ini`).
- **Composable upgrade specs:** SemVer-checked YAML specs with DAG `includes` (local & hash-verified
  HTTPS), `{{var}}` interpolation, declarative `when` conditions, and 21 built-in actions.
- **Resumable & verifiable:** Atomic `state.json` checkpoints across failures and multi-phase
  reboots, `OLD PACKAGES` / `NEW PACKAGES` snapshots, structured JSONL progress output, and
  post-upgrade verification.
- **Verified self-update:** Manifest-driven SHA-256 verified binary replacement with `.bak` rollback.

## Quickstart

```bash
# Validate a specification and inspect its topological execution plan
archupgrade validate specs/upstream/arch-base.yml
archupgrade plan specs/examples/winesapos-style.yml

# Dry-run an upgrade without mutating the system
archupgrade --dry-run apply specs/upstream/arch-base.yml

# Run an unattended upgrade (resumes automatically if interrupted)
sudo archupgrade apply specs/upstream/arch-base.yml

# Inspect persisted upgrade state
archupgrade status
archupgrade --progress-format json status

# Standalone curl-static / Pacman XferCommand replacement
archupgrade download --retry 10 --retry-delay 5 -o /path/to/file.zst https://example.org/file.zst

# Standalone crudini replacement (pacman.conf and sectionless /etc/default/grub)
archupgrade ini set /etc/default/grub "" GRUB_GFXMODE 1280x720,auto --no-spaces

# Check for or apply a verified self-update
archupgrade self-update --check-only
```

## Documentation & Specifications

- Formal YAML & CLI Specification: [docs/SPEC.md](docs/SPEC.md)
- Reusable Upstream Arch Specs: [specs/upstream/](specs/upstream/)
- Example & Derivative Specs: [specs/examples/](specs/examples/)
- Architecture & Implementation Roadmap: [PLAN.md](PLAN.md)

## Building a Static Binary

```bash
rustup target add x86_64-unknown-linux-musl
cargo build --release --target x86_64-unknown-linux-musl
bash scripts/audit-static-binary.sh target/x86_64-unknown-linux-musl/release/archupgrade
```

## License

GNU General Public License v3.0 — see [LICENSE](LICENSE).

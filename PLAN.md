# `archupgrade-rs` — Specification & Implementation Plan

> **Status:** Draft v1.1
> **Repository:** `winesapOS/archupgrade-rs` (GPL-3.0)
> **Lineage:** Expands upon `archupgrade-go/spec.md`, `winesapOS/winesapOS#711`
> (`#issuecomment-4052501336`), and real-world requirements from `winesapOS/scripts/winesapos-upgrade.sh`.

---

## 1. Vision, Goals, & Scope

`archupgrade` is a **statically compiled, zero-runtime-dependency, declarative upgrade and
profile-conversion engine for Arch Linux and Arch-based distributions**.

It replaces monolithic shell upgrade scripts (such as the ~1,900-line `winesapos-upgrade.sh`) with
composable, verifiable, idempotent YAML specs that handle unattended upgrades—even across multi-year
gaps with expired GPG keyrings, ancient `pacman` versions, old `glibc`, and upstream Arch Linux News
manual interventions.

### Primary Goals
1. **Unattended Arch Linux & Derivative Upgrades:** Automatically resolve upstream Arch Linux manual
   interventions (e.g., `jdk`/`jre` 21, `linux-firmware` 2025-06 split, Plasma 5→6, Pacman 6→7,
   `base-devel` meta-package, `gcc-libs` split) with zero interactive prompts.
2. **Multi-Distro & Multilib Support:** First-class support for Arch Linux, Manjaro, SteamOS,
   winesapOS, EndeavourOS, Garuda, ChimeraOS, and custom derivatives (including `multilib`).
3. **Profile / OS Conversion:** Compose declarative specs via `includes` to convert a minimal Arch
   Linux system or container (`bare metal`, `distrobox`/`toolbox`, `bootc`) into target profiles
   (e.g., `gaming_desktop`, `gaming_console`).
4. **Extreme Portability:** Single statically linked `musl` binary with **zero `glibc` or `libalpm.so`
   dynamic dependencies**, running reliably on systems dating back to 2021 (winesapOS 2.2.0 /
   SteamOS 3.0 / Arch 2021–2022 with Pacman 5.x–6.0 and old `glibc`).
5. **Resumable, State-Driven, & Verifiable:** Persistent progress tracking across failures and
   multi-phase reboots, dry-run planning, structured progress output for GUI wrappers (e.g.,
   `kdialog`), and post-upgrade verification.

### Non-Goals (and Clean Hook Boundaries)
- **No distro-specific hardcoding in the binary:** Never hardcode `winesapos` paths, URLs, or package
  names in Rust. All distro logic lives in YAML specs and optional pre/post shell hooks.
- **No GUI toolkit dependencies:** Do not link Qt/GTK/D-Bus. Emit structured progress events (`human`
  or `json` lines, or invoke `--progress-hook`) so external wrappers (like `kdialog`) drive UI bars.
- **Bespoke hardware/partition scripts stay in hooks or `shell` steps:** Tasks like `parted` on
  `wos-drive`, `dmidecode` MacBook checks, or custom git DKMS trees (`xpad-noone`) use `shell` actions
  or `--pre-hook` / `--post-hook` scripts.

### Requirements Traceability Matrix

| Source Requirement | Origin | `archupgrade-rs` Solution |
|---|---|---|
| Static binary, zero shared libs | `archupgrade-go`, `#4052501336` | `*-linux-musl` + pure-Rust (`rustls`), audited. |
| SemVer & recursive `includes` | `archupgrade-go` | SemVer check; DAG loader (local/HTTPS), dedup, cycle abort. |
| Phased upgrades & URL archives | `archupgrade-go` | `archive` backend (`https://`/`file://`), hashes, retries. |
| Resumable state & reboots | `archupgrade-go` | Atomic `state.json` (digest, phases, cross-phase flags). |
| Locked-client symlink mode | `archupgrade-go` | `argv[0]` guard printing notice when invoked as `pacman`. |
| Automatic distro detection | `#4052501336`, `winesapos` | `/etc/os-release` parser (`distro` / `distro_like`). |
| Pre-flight Internet check | `#4052501336`, `winesapos` | Pure-Rust HTTPS probe (`ping.archlinux.org`), `--offline`. |
| `pacman`/`curl`/`crudini` | `#4052501336`, `winesapos` | Native `download` + `ini` CLI; `pacman-static` resolver. |
| Package & version conditions | `#4052501336`, `winesapos` | Pure-Rust local ALPM DB reader + Arch `vercmp` engine. |
| File exists/content checks | `#4052501336`, `winesapos` | Declarative `file_exists`, `file_contains` (regex/text). |
| Remove & reinstall (`fatx`) | `#4052501336`, `winesapos` | Cross-phase persistent flags (`set_flag` + `when`). |
| Remove & replace packages | `#4052501336`, `winesapos` | `package_replace` (`-Rns`/`-Rn -dd`, Pacman/AUR/Flatpak). |
| Edit INI (`pacman.conf`/GRUB) | `#4052501336`, `winesapos` | Formatting-preserving pure-Rust INI editor + `ini` CLI. |
| Edit non-INI (`gai.conf`) | `#4052501336`, `winesapos` | `text_edit` (`ensure_line`, `remove_lines`, regex, block). |
| Pacman repair/mirrors/perms | `#1968321667`, `winesapos` | `pacman_repair`, `refresh_mirrors`, `--ask 4`, `alpm`. |
| Upgrade Flatpaks (sys/user) | `#4052501336`, `winesapos` | `flatpak` backend (`install`, `repair`, `update`, clean). |
| Post-upgrade `pacman`/AUR | `#4052501336`, `winesapos` | `verify` stage checking DB health, `-Sup`, `-Qua`, net. |
| Self-upgrade tool first | `#4052501336`, `winesapos` | Verified `self-update` manifest + atomic replace (`100`). |
| Historical Arch CI matrix | `#1890842242`, `#1913438609` | GitHub Actions E2E (2022–latest) + static linkage audits. |

---

## 2. Core Architecture & Portability Engineering

### 2.1 Why Static `musl` (Zero `glibc` Dependency)
On an Arch system un-upgraded for 2–5 years (winesapOS 2.2.0 or SteamOS 3.0), host `glibc` may be
`2.33`–`2.35`, and mid-upgrade shared libraries (`openssl`, `curl`, `libarchive`, `gpgme`, `libalpm`)
can break or bump SONAMEs.

- **Build Targets:** `x86_64-unknown-linux-musl` (Tier 1) and `aarch64-unknown-linux-musl` (Tier 2).
- **Linker Config:** Static CRT (`+crt-static`) via `.cargo/config.toml` so `PT_INTERP` is absent and
  `DT_NEEDED` is empty.
- **Pure-Rust Crate Stack (Zero Dynamic C Libs):**
  - **HTTP/TLS:** `ureq` (or `reqwest` without default features) with `rustls` + embedded Mozilla root
    CAs (`webpki-roots`), so HTTPS works even when host `/etc/ssl/certs` has expired roots.
  - **Hashing:** `sha2`, `blake3`.
  - **Archives (extracting bootstrapped `pacman-static` packages):** `tar`, `ruzstd`, `lzma-rs`.
  - **YAML/JSON/SemVer/Regex:** `serde`, `serde_yaml_ng`, `serde_json`, `semver`, `regex`.
  - **CLI & Logging:** `clap` (derive), `tracing` + `tracing-subscriber`.
  - **Syscalls:** `rustix` or `nix` (`statvfs`, `sync`, `flock`, `chown`/`chmod`, privilege drops).
- **CI Static Verification Gate:** Every build verifies:
  - `file` output contains `statically linked`.
  - `readelf -d` contains **zero** `NEEDED` entries.
  - `readelf --dyn-syms` contains **zero** `GLIBC_` symbols.

### 2.2 Old Pacman Compatibility: Pure-Rust ALPM DB Reader + Pluggable Backend
Dynamically linking `libalpm.so` (as `archupgrade-go` did via `go-alpm`) breaks across Pacman 5→6→7
(`libalpm.so.12`–`.15`). Instead, `archupgrade-rs` separates **inspection** from **execution**:

1. **Read-Only Package Inspection (Pure Rust, ABI-Independent):**
   - Reads `<root>/var/lib/pacman/local/*/desc` directly (stable across Pacman 4.x–7.x: `%NAME%`,
     `%VERSION%`, `%PROVIDES%`, `%DEPENDS%`, `%REASON%`).
   - Implements Arch's exact `alpm_pkg_vercmp` in pure Rust, tested against Pacman's `vercmptest`
     vectors. Works with zero subprocess overhead even when `/usr/bin/pacman` is broken.
2. **Package Transactions (Pluggable `PackageBackend` Trait):**
   - Primary backend resolves **`pacman-static`** in priority order:
     1. Explicit `--pacman-bin <path>` or spec `tools.pacman_static.path`
     2. `/usr/bin/pacman-static`
     3. `/usr/local/bin/pacman-static`
     4. Optional hash-verified bootstrap download checking `min_version` (e.g., `7.0.0`)
     5. Fallback `/usr/bin/pacman` (with version-aware flag adaptation)
   - **Version-Aware Quirks:** Parses `pacman --version`; applies `--noconfirm` and `--ask 4`
     (`ALPM_QUESTION_CONFLICT_PKG`); handles Pacman 6.1.0 `XferCommand` bug and Pacman 7.0 `alpm`
     directory ownership; supports `--root` / `--dbpath` for `bootc` and chroot builds.
   - **Additional Backends:**
     - `ArchiveBackend`: Fetches `https://` or `file://` `.pkg.tar.*`, verifies mandatory hash with
       retries and corrupt-file deletion, installs via `pacman -U --noconfirm`.
     - `AurBackend`: Resolves `paru-static` → `paru` → `yay`, drops privileges to configured non-root
       user, passes `--pacman <resolved_pacman>`, handles `paru` vs `yay` flags (e.g., `-Qua`).
     - `FlatpakBackend`: Runs `install`, `repair`, `update`, `uninstall --unused` for `--system` and
       `--user` scopes when `flatpak` is present.

### 2.3 Pure-Rust Built-in Utilities: `curl-static` & `crudini` Replacements
Both utilities are implemented natively in pure Rust and exposed **both as YAML spec actions AND as
standalone CLI subcommands** so shell hooks, Pacman `XferCommand`, and users need zero external tools:

- **File Downloader (`file_download` action + `archupgrade download` CLI — `curl-static` replacement):**
  - Pure-Rust HTTPS (`rustls` + embedded `webpki-roots`).
  - Redirects, fail-on-HTTP-error, `-o`/`--output`, `--output-dir`, stdout default, `--connect-timeout`,
    `--timeout`, `--retry <N>`, `--retry-delay <secs>`, HTTP `Range` resume (`-C`/`--continue`).
  - Optional `--sha256` / `--sha512` / `--blake3` checksum verification and atomic writes.
  - Drop-in Pacman `XferCommand` support (`archupgrade download --connect-timeout 60 --retry 10 -o %o %u`).
- **INI Editor (`ini_edit` action + `archupgrade ini` CLI — `crudini` replacement):**
  - Line-preserving parser/serializer keeping comments, blank lines, ordering, and duplicate keys
    (`Include`, `Server`).
  - CLI subcommands: `archupgrade ini get|set|del|rename-section|ensure-section`.
  - Operations: `get_key`, `set_key` (`--no-spaces` for GRUB `KEY=VALUE` vs `KEY = VALUE`),
    `enable_flag`/`disable_flag` (e.g., `Color`), `delete_key`, `delete_section`, `rename_section`,
    `ensure_section` (`before`/`after` positioning), and `section: ""` for sectionless files.
  - Atomic writes preserving file permissions.
- **Non-INI Editor (`text_edit` action):**
  - `ensure_line`, `remove_lines`, `replace_regex`, `write_if_not_matching` (atomic & idempotent).

### 2.4 Safety, Temp Storage, Concurrency, Logging, & Exit Codes
- **Temporary Directory Policy:** Never hardcode `/tmp/`. Use `--temp-dir` / `$TMPDIR`, defaulting to
  `<root>/var/cache/archupgrade/tmp` when running as root and `~/tmp/archupgrade` for non-root,
  development, and test runs (avoiding small RAM-backed `/tmp` filesystems).
- **Instance Lock:** Exclusive `flock` on `<root>/run/archupgrade.lock` (or `~/tmp/archupgrade.lock`
  in non-root/dev mode).
- **Persistent Resumable State:** Atomic `<root>/var/lib/archupgrade/state.json` storing spec SHA-256
  digest, completed phases/steps, named `set_flag` flags (surviving reboots), and reboot marker.
  Controlled via `--resume`, `--fresh`, and `--dry-run`.
- **Dual Logging & Snapshots:** Streams to console and `<root>/var/log/archupgrade/upgrade_<TS>.log`
  (`--log-file`). Records `OLD PACKAGES` before phase 1 and `NEW PACKAGES` after finalization.
- **Structured Progress Output:** `--progress-format human|json|quiet` (JSONL events with `event`,
  `phase`, `current`, `total`, `message`) plus optional `--progress-hook <cmd>` for `kdialog`/UI bridges.
- **Exit Codes:** `0` success, `1` fatal error, `2` CLI/spec validation error, `3` preflight failure,
  `4` partial failure or failed verification, `100` self-update applied (re-run required), `101` reboot
  required (`--no-reboot`).

### 2.5 Repository & Module Layout
```text
archupgrade-rs/
├── .cargo/config.toml            # musl static CRT config
├── .editorconfig                 # spaces only, 120-char line limit
├── rustfmt.toml                  # max_width = 120, hard_tabs = false
├── .github/workflows/
│   ├── ci.yml                    # fmt, clippy, limits, tests, musl audit, old-GLIBC smoke
│   ├── e2e-upgrades.yml          # historical Arch Archive container upgrade matrix
│   └── release.yml               # multi-arch musl builds, SHA256SUMS, GitHub Releases
├── Cargo.toml
├── PLAN.md
├── README.md
├── LICENSE                       # GPL-3.0
├── docs/SPEC.md
├── specs/
│   ├── examples/                 # minimal.yml, pinned-archives.yml, winesapos-style.yml
│   └── upstream/                 # arch-base.yml, arch-news-*.yml, manjaro-keyrings.yml
├── src/
│   ├── main.rs                   # entrypoint, argv[0] symlink guard, exit dispatch
│   ├── lib.rs
│   ├── cli.rs                    # apply, validate, plan, status, download, ini, self-update
│   ├── error.rs                  # typed errors & exit code mapping
│   ├── logging.rs                # dual console/file logger & progress emitter
│   ├── alpm_db/                  # local DB reader (mod.rs) & pure-Rust vercmp (vercmp.rs)
│   ├── sysinfo/                  # os-release, statvfs, temp dir, flock (mod.rs, lock.rs)
│   ├── net/                      # rustls HTTP client & streaming integrity (mod.rs, integrity.rs)
│   ├── spec/                     # schema.rs, loader.rs, vars.rs, validator.rs, mod.rs
│   ├── conditions/mod.rs         # declarative `when` evaluator
│   ├── tools/mod.rs              # pacman-static / paru-static / yay / flatpak resolver
│   ├── backends/                 # mod.rs, pacman.rs, archive.rs, aur.rs, flatpak.rs
│   ├── actions/                  # mod.rs, ini.rs, text.rs, file.rs, systemd.rs, shell.rs
│   ├── state/mod.rs              # atomic state.json persistence & flags
│   ├── engine/                   # mod.rs, preflight.rs, verify.rs
│   └── self_update.rs            # manifest check, verify, atomic binary replacement
└── tests/                        # spec_loader, vercmp, ini_editor, engine_mock, fixtures/
```

### 2.6 Engineering, Formatting, & Development Standards
- **Line Length:** Maximum **120 characters** across all source files, configs, YAML specs, and docs
  (`rustfmt.toml`: `max_width = 120`; `.editorconfig`: `max_line_length = 120`).
- **Indentation:** **Spaces only** (no tabs). 4 spaces for Rust; 2 spaces for YAML/JSON/TOML.
- **File Length Limit:** No code file or document may exceed **1,000 lines**. Split growing modules
  into clean submodules early; enforced automatically in CI.
- **Minimal Comments, Readable Code:** Prefer clear types, naming, and small cohesive functions over
  comments. Avoid comments where code is self-explanatory; when a comment is genuinely needed, aim for
  **1 line** and never exceed **3 lines**.
- **Rust Conventions:** Follow idiomatic Rust practices from
  `https://github.com/leonardomso/rust-skills` (explicit error handling, zero `.unwrap()` in runtime
  paths, clean ownership/borrowing, focused traits).
- **Temporary Files in Dev/Tests:** Use `~/tmp/` (via `TMPDIR` or test helpers) rather than `/tmp/`.
- **One-Off Local Dev Tools (Nix):** Run ad-hoc tooling via
  `nix shell nixpkgs#<pkg> -c <command> [args]` (or `nix-shell -p <pkg> --run "..."` fallback).

---

## 3. Expanded Specification Format (`v1.0.0`)

Expands `archupgrade-go/spec.md` while keeping backwards-aligned core concepts (`version`, `includes`,
`upgrade.phases`, pinned `packages`, `finalize`).

### 3.1 Key Specification Rules
1. **`version` (required):** SemVer string (e.g., `"1.0.0"`). Rejects unsupported newer major versions.
2. **`includes` (optional):** Ordered local relative paths or hash-verified remote entries:
   ```yaml
   includes:
     - "./upstream/arch-news-jdk21.yml"
     - url: "https://example.org/specs/manjaro-keyrings.yml"
       sha256: "<sha256-hex>"
   ```
   Nested specs execute **before** their host in order, execute **once** at first import (deduped by
   canonical path/URL), and abort immediately on circular includes with a cycle trace.
3. **`vars` (optional):** Default variables overridable via `--var key=value` or env. Built-in
   read-only variables: `archupgrade_bin`, `distro`, `distro_like`, `arch`, `root`, `user`,
   `pacman_bin`, `aur_bin`.
4. **`self_update` (optional):** Manifest URL for verified binary upgrade before running phases.
5. **`preflight` (optional):**
   ```yaml
   preflight:
     require_root: true
     required_space: "5GiB"
     connectivity:
       enabled: true
       url: "https://ping.archlinux.org/"
       expected_body: "This domain is used for connectivity checking"
       timeout_secs: 15
       retries: 3
     tools:
       pacman_static:
         prefer: true
         min_version: "7.0.0"
       aur:
         prefer:
           - "paru-static"
           - "paru"
           - "yay"
         user: "{{user}}"
   ```
6. **`when` Conditions (phase-level or action-level):**
   Supports `distro`, `distro_like`, `package_installed` (exact or `regex`), `package_not_installed`,
   `package_version` (`op` ∈ `==`, `!=`, `<`, `<=`, `>`, `>=` via `vercmp`), `file_exists`,
   `file_not_exists`, `file_contains`, `file_not_contains`, `command_exists`, `service_enabled`,
   `service_active`, `flag`, `var`, `command_succeeds`, and combinators (`all`, `any`, `not`):
   ```yaml
   when:
     distro:
       - "arch"
       - "manjaro"

   when:
     package_installed:
       regex: "^electron[0-9]+"

   when:
     package_version:
       name: "pacman"
       op: ">="
       version: "6.1.0"

   when:
     file_contains:
       path: "/etc/gai.conf"
       pattern: "^precedence ::ffff:0:0/96  100$"
       regex: true

   when:
     var:
       name: "image_type"
       neq: "minimal"

   when:
     all:
       - distro_like: "arch"
       - command_exists: "flatpak"
       - not:
           file_exists: "/etc/systemd/system/snapper-cleanup-hourly.timer"
   ```
7. **`upgrade.phases` (ordered, unique `name` per spec):**
   Fields: `name`, `message`, `when`, `backend` (`pacman`|`archive`|`aur`|`flatpak`|`none`),
   `preinstall`, `packages`, `actions`, `postinstall`, `reboot`.
   Pinned URL archive entries require `name`, `url`, `hash`, and `hash-algorithm`:
   ```yaml
   packages:
     - name: "chaotic-keyring"
       url: "https://cdn-mirror.chaotic.cx/chaotic-aur/chaotic-keyring.pkg.tar.zst"
       hash: "<sha256-hex>"
       hash-algorithm: "sha256"
   ```
   Supported `actions`: `package_install`, `package_remove`, `package_replace`, `system_upgrade`,
   `remove_orphans`, `pacman_repair`, `refresh_mirrors`, `keyring_refresh`, `fix_pacman_permissions`,
   `aur_upgrade`, `flatpak_upgrade`, `ini_edit`, `text_edit`, `file_write`, `file_remove`,
   `file_download`, `symlink`, `systemd`, `set_flag`, `shell`.
8. **`finalize` (optional):**
   `shell`, `file_write`, `file_remove`, `clean-caches`, `sync` (default `true`), `verify`
   (`pacman_up_to_date`, `aur_up_to_date`, `connectivity`, `assertions`), and `reboot`.

### 3.2 Annotated Example Spec (`v1.0.0`)
```yaml
version: "1.0.0"

vars:
  user: "winesap"
  image_type: "performance"

includes:
  - "./upstream/arch-news-jdk21.yml"
  - "./upstream/arch-news-linux-firmware-2025-06.yml"

self_update:
  enabled: true
  manifest_url: "https://github.com/winesapOS/archupgrade-rs/releases/latest/download/manifest.json"

preflight:
  require_root: true
  required_space: "4GiB"
  connectivity:
    enabled: true
    url: "https://ping.archlinux.org/"
    expected_body: "This domain is used for connectivity checking"
  tools:
    pacman_static:
      prefer: true
      min_version: "7.0.0"
      bootstrap:
        url: "https://example.org/repo/pacman-static-7.0.0-x86_64.pkg.tar.xz"
        hash: "<sha256-hex>"
        hash-algorithm: "sha256"
    aur:
      prefer:
        - "paru-static"
        - "paru"
        - "yay"
      user: "{{user}}"

upgrade:
  phases:
    - name: "prepare-pacman-and-keyrings"
      message: "Preparing Pacman configuration and updating GPG keyrings..."
      actions:
        - systemd:
            action: stop_and_mask
            units:
              - "packagekit"
            ignore_missing: true
        - ini_edit:
            path: "/etc/pacman.conf"
            ops:
              - delete_section: "community"
              - delete_section: "community-testing"
              - delete_key:
                  section: "options"
                  key: "SyncFirst"
              - ensure_section:
                  section: "winesapos-rolling"
                  before: "core"
              - set_key:
                  section: "winesapos-rolling"
                  key: "Server"
                  value: "https://winesapos.lukeshort.cloud/repo/$repo/$arch"
        - when:
            all:
              - package_version:
                  name: "pacman"
                  op: ">="
                  version: "6.1.0"
              - package_version:
                  name: "pacman"
                  op: "<"
                  version: "6.1.1"
          ini_edit:
            path: "/etc/pacman.conf"
            ops:
              - delete_key:
                  section: "options"
                  key: "XferCommand"
        - when:
            not:
              all:
                - package_version:
                    name: "pacman"
                    op: ">="
                    version: "6.1.0"
                - package_version:
                    name: "pacman"
                    op: "<"
                    version: "6.1.1"
          ini_edit:
            path: "/etc/pacman.conf"
            ops:
              - set_key:
                  section: "options"
                  key: "XferCommand"
                  value: "{{archupgrade_bin}} download --retry 10 --retry-delay 5 -o %o %u"
        - pacman_repair:
            only_if_corrupt: true
        - refresh_mirrors:
            only_on_sync_failure: true
        - when:
            distro: "manjaro"
          package_install:
            backend: pacman
            packages:
              - "archlinux-keyring"
              - "manjaro-keyring"
        - when:
            not:
              distro: "manjaro"
          package_install:
            backend: pacman
            packages:
              - "archlinux-keyring"

    - name: "pre-upgrade-interventions"
      message: "Applying package replacements and pre-upgrade fixes..."
      actions:
        - when:
            package_version:
              name: "fatx"
              op: "<"
              version: "1.9"
          set_flag: "reinstall_fatx"
        - when:
            flag: "reinstall_fatx"
          package_remove:
            packages:
              - "fatx"
            recursive: true
            nosave: true
        - when:
            package_installed: "steamtinkerlaunch"
          package_replace:
            remove:
              - "steamtinkerlaunch"
            install_backend: aur
            install:
              - "steamtinkerlaunch-git"
        - when:
            file_exists: "/usr/lib/systemd/system/sleep-rfkill.service"
          systemd:
            action: disable_now
            units:
              - "sleep-rfkill"
        - when:
            file_exists: "/usr/lib/systemd/system/sleep-rfkill.service"
          file_remove:
            - "/usr/lib/systemd/system/sleep-rfkill.service"
        - file_download:
            url: "https://raw.githubusercontent.com/libimobiledevice/usbmuxd/master/udev/39-usbmuxd.rules.in"
            path: "/usr/lib/udev/rules.d/39-usbmuxd.rules"
            sha256: "<sha256-hex>"
        - text_edit:
            path: "/etc/gai.conf"
            op: write_if_not_matching
            pattern: "^precedence ::ffff:0:0/96  100$"
            regex: true
            content: |
              label  ::1/128       0
              label  ::/0          1
              label  2002::/16     2
              label ::/96          3
              label ::ffff:0:0/96  4
              precedence  ::1/128       50
              precedence  ::/0          40
              precedence  2002::/16     30
              precedence ::/96          20
              precedence ::ffff:0:0/96  100

    - name: "full-system-upgrade"
      message: "Upgrading all system packages..."
      actions:
        - system_upgrade:
            ask_replace: true
            retry_with_mirror_refresh: true
            retry_overwrite_glob: "*"
        - fix_pacman_permissions:
            enabled: true
        - remove_orphans:
            enabled: true

    - name: "flatpak-and-aur-upgrade"
      message: "Upgrading Flatpak and AUR packages..."
      actions:
        - when:
            command_exists: "flatpak"
          flatpak_upgrade:
            system: true
            user: "{{user}}"
            repair: true
            uninstall_unused: true
        - aur_upgrade:
            retry_overwrite_glob: "*"
        - when:
            flag: "reinstall_fatx"
          package_install:
            backend: pacman
            packages:
              - "fatx"

finalize:
  shell:
    - "mkinitcpio -P"
    - "grub-mkconfig -o /boot/grub/grub.cfg"
    - "systemctl unmask packagekit || true"
  clean-caches: false
  sync: true
  verify:
    pacman_up_to_date: true
    aur_up_to_date: true
    connectivity: true
  reboot: false
```

---

## 4. CI/CD, Static Linking Audits, & Compatibility Matrix

### 4.1 Static Build & Formatting Config
- `Cargo.toml`: Release profile with `opt-level = 3`, `lto = true`, `codegen-units = 1`,
  `strip = "symbols"`, `panic = "abort"`, plus pinned `rust-version` MSRV.
- `.cargo/config.toml`: `rustflags = ["-C", "target-feature=+crt-static"]` for
  `x86_64-unknown-linux-musl` and `aarch64-unknown-linux-musl`.
- `rustfmt.toml` & `.editorconfig`: `max_width = 120`, spaces only (`hard_tabs = false`).

### 4.2 GitHub Actions Workflows

1. **`.github/workflows/ci.yml` (every PR & push to `main`):**
   - **Lint, Format, & Hygiene:** `cargo fmt --all -- --check`, `cargo clippy --all-targets
     --all-features -- -D warnings`, plus a repository check enforcing ≤ 120 chars/line, no tabs,
     and ≤ 1,000 lines per code/doc file.
   - **Test Suite:** `cargo test --all-targets` (unit, mock-backend, and fixture tests).
   - **Static `musl` Build:** Build `x86_64-unknown-linux-musl` and cross-build
     `aarch64-unknown-linux-musl`.
   - **Static Linkage & Old-GLIBC Audit:**
     - Assert `file` reports `statically linked`, `readelf -d` has zero `NEEDED`, and `readelf
       --dyn-syms` has zero `GLIBC_` symbols.
     - Run the binary inside `debian:buster-slim` (glibc 2.28), `ubuntu:20.04` (glibc 2.31),
       `alpine:3.16`, and an older `archlinux` image (`--version`, `validate`, `plan --dry-run`).

2. **`.github/workflows/e2e-upgrades.yml` (nightly, manual dispatch, release PRs):**
   - Historical Arch Linux Archive container upgrade matrix:
     `2022-01-27`, `2022-06-01`, `2023-01-01`, `2023-07-01`, `2024-01-01`, `2024-06-01`,
     `2025-01-01`, and `latest`.
   - Each cell optionally pre-installs trigger packages (`jdk-openjdk`, `linux-firmware`), runs
     `archupgrade apply specs/upstream/arch-base.yml --no-reboot`, verifies exit `0`, zero pending
     updates (`pacman -Sup`), healthy DB, and idempotent re-run.

3. **`.github/workflows/release.yml` (tagged releases `v*`):**
   - Builds stripped static `musl` binaries (`x86_64` & `aarch64`), re-runs linkage audit, generates
     `SHA256SUMS` + `manifest.json`, attests build provenance, and publishes GitHub Release.

---

## 5. Commit-by-Commit Implementation Roadmap

Each milestone breaks down into small, focused, independently testable commits keeping CI green.

### Milestone 0 — Scaffolding, Style Enforcement, Static `musl` Build, & CI
- **`M0.1` — `chore(init): initialize Cargo package, formatting rules, and musl config`**
  - Files: `Cargo.toml`, `.cargo/config.toml`, `rustfmt.toml`, `.editorconfig`, `src/main.rs`,
    `src/lib.rs`, `README.md`.
  - Configure GPL-3.0 metadata, `max_width = 120`, spaces-only rules, static `musl` targets, release
    profile, and `--version` stub.
  - Verify: `cargo build --release --target x86_64-unknown-linux-musl` produces a static binary.
- **`M0.2` — `ci(core): add PR workflow with fmt, clippy, file limits, musl build, and linkage audit`**
  - Files: `.github/workflows/ci.yml`.
  - Enforce `cargo fmt --check`, `clippy -D warnings`, ≤ 120 char width / ≤ 1,000 line file check /
    no tabs, `readelf` zero-`NEEDED`/zero-`GLIBC_` audit, and legacy-container smoke tests.
  - Verify: CI passes cleanly on GitHub Actions.
- **`M0.3` — `feat(cli): add clap CLI skeleton, typed errors, exit codes, and dual logging`**
  - Files: `src/cli.rs`, `src/error.rs`, `src/logging.rs`, `src/main.rs`.
  - Subcommands: `apply`, `validate`, `plan`, `status`, `download`, `ini`, `self-update`; global flags
    including `--root`, `--temp-dir`, `--log-file`, `--progress-format`, `--var`, `--dry-run`,
    `--offline`, `--no-reboot`, `--resume`, `--fresh`, `--pacman-bin`.
  - Verify: Unit tests for CLI parsing, exit codes (`0`/`1`/`2`/`3`/`4`/`100`/`101`), progress JSON.

### Milestone 1 — Specification Schema, Parser, Variables, & Recursive Includes
- **`M1.1` — `feat(spec): define v1.0 YAML spec AST and SemVer compatibility check`**
  - Files: `src/spec/mod.rs`, `src/spec/schema.rs`.
  - Serde structs for `version`, `vars`, `includes`, `self_update`, `preflight`, `upgrade.phases`,
    `actions`, `conditions`, `finalize`; reject unsupported newer major versions.
  - Verify: Unit tests covering minimal, full, and invalid specs.
- **`M1.2` — `feat(spec): implement recursive includes loader with dedup and cycle detection`**
  - Files: `src/spec/loader.rs`, `tests/spec_loader_tests.rs`, `tests/fixtures/`.
  - Resolve relative paths without `chdir`; execute nested before host; deduplicate diamond includes;
    abort on cycles with full cycle trace.
  - Verify: Tests for linear, nested subdir, diamond dedup, and cycle detection.
- **`M1.3` — `feat(spec): add semantic validator and safe variable interpolation`**
  - Files: `src/spec/validator.rs`, `src/spec/vars.rs`.
  - Validate unique phase names, mandatory archive hashes/algorithms, valid `when` predicates, and
    `{{var}}` substitution with `--var` override precedence.
  - Verify: Unit tests for validation failures and variable resolution.
- **`M1.4` — `feat(cli): wire validate and plan subcommands`**
  - Files: `src/main.rs`, `src/cli.rs`.
  - Verify: Integration tests running `validate` and `plan` on fixture specs.

### Milestone 2 — Pure-Rust Local ALPM DB Reader, `vercmp`, & System Info
- **`M2.1` — `feat(alpm): implement pure-Rust Arch alpm_pkg_vercmp`**
  - Files: `src/alpm_db/vercmp.rs`, `tests/vercmp_tests.rs`.
  - Verify: 50+ ported Pacman `vercmptest` edge-case vectors pass.
- **`M2.2` — `feat(alpm): implement pure-Rust local Pacman DB reader`**
  - Files: `src/alpm_db/mod.rs`.
  - Parse `<root>/var/lib/pacman/local/*/desc` for exact lookup, regex match, and package snapshots.
  - Verify: Unit tests with Pacman 5/6/7 `desc` fixtures.
- **`M2.3` — `feat(sysinfo): add os-release detector, disk space check, temp dir, and flock`**
  - Files: `src/sysinfo/mod.rs`, `src/sysinfo/lock.rs`.
  - Parse `/etc/os-release`, check `statvfs`, resolve `--temp-dir`/`$TMPDIR`/`~/tmp/archupgrade`,
    and acquire exclusive `flock`.
  - Verify: Unit tests for Arch/Manjaro/SteamOS/winesapOS `os-release`, space parsing, lock contention.

### Milestone 3 — Pure-Rust Networking, `download` CLI, & Remote Includes
- **`M3.1` — `feat(net): add pure-Rust rustls HTTP client with embedded webpki roots and retries`**
  - Files: `src/net/mod.rs`.
  - Timeouts, retry backoff, redirects, and `connectivity` check (`https://ping.archlinux.org/`).
  - Verify: Tests against local mock HTTP server for success, retry, timeout, body mismatch.
- **`M3.2` — `feat(net): add streaming hash verifier, HTTP resume, and retry-or-delete downloader`**
  - Files: `src/net/integrity.rs`.
  - Stream SHA-256/SHA-512/BLAKE3, support HTTP `Range` resume (`-C`), atomic rename, delete corrupt
    files after exhausted retries.
  - Verify: Tests for valid download, resume, hash mismatch retry, and guaranteed corrupt-file cleanup.
- **`M3.3` — `feat(cli): wire download subcommand as standalone curl-static replacement`**
  - Files: `src/cli.rs`, `src/main.rs`, `src/net/mod.rs`.
  - Expose `archupgrade download <url>` (`-o`, `--output-dir`, `--connect-timeout`, `--timeout`,
    `--retry`, `--retry-delay`, `-C`, checksum flags, and Pacman `XferCommand` `-o %o %u` support).
  - Verify: Integration tests against mock HTTP server including `XferCommand` invocation shape.
- **`M3.4` — `feat(spec): support hash-verified remote HTTPS includes`**
  - Files: `src/spec/loader.rs`.
  - Support remote `includes` entries (`url` + `sha256`), cached & deduped, rejected if `--offline`.
  - Verify: Mock HTTP server nested YAML tests.

### Milestone 4 — Declarative Condition Engine (`when`) & Persistent State
- **`M4.1` — `feat(state): implement atomic persistent upgrade state and cross-phase flags`**
  - Files: `src/state/mod.rs`.
  - Atomic `state.json` persistence for spec digest, completed phases/steps, `set_flag`, reboot state.
  - Verify: Save/load, resume match/mismatch, `--fresh`, and flag persistence tests.
- **`M4.2` — `feat(conditions): implement declarative when evaluator`**
  - Files: `src/conditions/mod.rs`.
  - All predicates (`distro`, `package_*`, `file_*`, `command_exists`, `service_*`, `flag`, `var`,
    `command_succeeds`) plus `all`/`any`/`not` combinators.
  - Verify: Unit tests for every predicate and nested boolean expression.

### Milestone 5 — Pure-Rust INI (`crudini`), Text, File, Systemd, & Shell Actions
- **`M5.1` — `feat(actions): implement formatting-preserving Pacman & GRUB INI editor`**
  - Files: `src/actions/ini.rs`, `tests/ini_editor_tests.rs`.
  - `get_key`, `set_key` (`no_spaces`), `enable_flag`/`disable_flag`, `delete_key`, `delete_section`,
    `rename_section`, `ensure_section` (`before`/`after`), sectionless `""` mode; preserves comments
    and duplicate keys.
  - Verify: Golden-file tests on realistic `/etc/pacman.conf` and `/etc/default/grub`.
- **`M5.2` — `feat(cli): wire ini subcommand as standalone crudini replacement`**
  - Files: `src/cli.rs`, `src/main.rs`, `src/actions/ini.rs`.
  - Expose `archupgrade ini get|set|del|rename-section|ensure-section` (`""` sectionless support,
    `--no-spaces`, `--create`, atomic in-place writes).
  - Verify: CLI integration tests on temp copies of `pacman.conf` and `grub`.
- **`M5.3` — `feat(actions): implement non-INI text_edit action`**
  - Files: `src/actions/text.rs`.
  - `ensure_line`, `remove_lines`, `replace_regex`, `write_if_not_matching`.
  - Verify: Tests covering `/etc/gai.conf`, `/etc/environment`, `/etc/fstab`, `/etc/makepkg.conf`.
- **`M5.4` — `feat(actions): implement atomic file_write, file_remove, file_download, symlink, copy`**
  - Files: `src/actions/file.rs`.
  - Parent dir creation, `mode`/`owner`, hash-verified `file_download` with rollback on failure.
  - Verify: Unit tests in `~/tmp` test directories.
- **`M5.5` — `feat(actions): implement systemd and shell actions with privilege dropping`**
  - Files: `src/actions/systemd.rs`, `src/actions/shell.rs`.
  - Container-safe `systemd` operations; `shell` with `ARCHUPGRADE_*` env vars (including
    `ARCHUPGRADE_BIN`), dual logging, and optional `as_user`.
  - Verify: Mocked command-runner tests + real shell tests.

### Milestone 6 — Tool Resolver & Pluggable Package Backends
- **`M6.1` — `feat(backends): define mockable CommandRunner and PackageBackend trait`**
  - Files: `src/backends/mod.rs`.
  - Verify: Mock runner unit tests.
- **`M6.2` — `feat(tools): implement static tool resolver and verified pacman-static bootstrapper`**
  - Files: `src/tools/mod.rs`.
  - Resolve `pacman-static` (with optional hash-verified download/extract & `min_version`) → `pacman`;
    resolve `paru-static` → `paru` → `yay` and `flatpak`.
  - Verify: Version parsing (`v5.2.2`, `v6.1.0`, `v7.0.0`), fallback order, archive extraction tests.
- **`M6.3` — `feat(backends): implement Pacman backend (install, remove, replace, upgrade, orphans)`**
  - Files: `src/backends/pacman.rs`.
  - `--root`/`--dbpath`, `--noconfirm`, `--ask 4`, `nodeps` `0`/`1`/`2`, `nosave`, `recursive`,
    `overwrite`, `remove_orphans`, `clean_cache`.
  - Verify: Unit tests asserting exact argument lists for every flag combination.
- **`M6.4` — `feat(backends): add Pacman repair, mirror refresh, keyring refresh, and perms fix`**
  - Files: `src/backends/pacman.rs`.
  - Corruption detection, `repair_pacman`, `refresh_mirrors`, `keyring_refresh`, `root:alpm` `0775`.
  - Verify: Mocked sync-failure → mirror-refresh → retry tests.
- **`M6.5` — `feat(backends): implement pinned ArchiveBackend (https:// & file://)`**
  - Files: `src/backends/archive.rs`.
  - Verify: Mock HTTP server + mock Pacman `-U` batch install tests.
- **`M6.6` — `feat(backends): implement non-root AUR backend and Flatpak backend`**
  - Files: `src/backends/aur.rs`, `src/backends/flatpak.rs`.
  - Verify: Privilege-dropped `paru`/`yay` (`-Qua`, `--pacman`) and system/user `flatpak` tests.

### Milestone 7 — Upgrade Orchestrator Engine, Pre-Flight, Finalize, & Verify
- **`M7.1` — `feat(engine): implement preflight runner (root, lock, space, connectivity, tools)`**
  - Files: `src/engine/preflight.rs`.
  - Verify: Offline, `--offline`, low-space, and lock-contention exit code `3` tests.
- **`M7.2` — `feat(engine): implement phased orchestrator with dry-run, resume, and reboot handling`**
  - Files: `src/engine/mod.rs`, `src/actions/mod.rs`.
  - Topological spec execution, `OLD PACKAGES` snapshot, condition gating, checkpointing, progress
    events, reboot/`--no-reboot` exit `101`.
  - Verify: End-to-end mocked engine tests (`tests/engine_mock_tests.rs`).
- **`M7.3` — `feat(engine): implement finalization, sync, and post-upgrade verification`**
  - Files: `src/engine/verify.rs`, `src/engine/mod.rs`.
  - Run `finalize`, `sync()`, `NEW PACKAGES` snapshot, and `verify` (`-Sup`, `-Qua`, connectivity,
    assertions), returning exit `4` on partial failure.
  - Verify: Clean exit `0` vs. remaining-updates exit `4` tests.
- **`M7.4` — `feat(cli): implement argv[0] locked-client symlink guard and status subcommand`**
  - Files: `src/main.rs`, `src/cli.rs`.
  - Verify: `argv[0]` detection and `status` output tests.

### Milestone 8 — Self-Update Mechanism
- **`M8.1` — `feat(self-update): implement manifest-based verified self-update with atomic replace`**
  - Files: `src/self_update.rs`, `src/cli.rs`, `src/engine/mod.rs`.
  - Fetch `manifest.json`, compare SemVer, verify SHA-256, atomic replace with `.bak` rollback, exit
    `100` (or `--auto-reexec`).
  - Verify: Mock release server tests (up-to-date, valid update, bad hash, rollback).

### Milestone 9 — Upstream Arch Intervention Specs & winesapOS Reference Spec
- **`M9.1` — `feat(specs): add reusable upstream Arch base and News intervention specs`**
  - Files: `specs/upstream/arch-base.yml`, `arch-news-jdk21.yml`, `arch-news-linux-firmware-2025-06.yml`,
    `arch-news-pacman7.yml`, `arch-news-plasma6.yml`, `manjaro-keyrings.yml`.
  - Verify: `archupgrade validate` passes on every spec in CI.
- **`M9.2` — `docs(spec): write docs/SPEC.md and winesapOS migration example spec`**
  - Files: `docs/SPEC.md`, `specs/examples/winesapos-style.yml`, `README.md`.
  - Document directives, exit codes, progress JSON schema (with `kdialog` bridge example), and
    `winesapos-upgrade.sh` parity mapping. Keep every doc file ≤ 1,000 lines and ≤ 120 chars/line.
  - Verify: `validate` + `plan --dry-run` pass on all examples.

### Milestone 10 — Historical Container E2E Matrix & Release Pipeline
- **`M10.1` — `ci(e2e): add historical Arch Linux Archive container upgrade test matrix`**
  - Files: `.github/workflows/e2e-upgrades.yml`, `scripts/ci-e2e-container.sh`.
  - Verify: Unattended upgrades from `2022-01-27`–`latest` pass with zero pending updates.
- **`M10.2` — `ci(release): add tag-triggered multi-arch static release workflow and manifest`**
  - Files: `.github/workflows/release.yml`.
  - Verify: Pre-release tag (`v0.1.0-alpha.1`) publishes audited static assets + `manifest.json`.

---

## 6. Key Risks, Mitigations, & Open Questions

### Risks & Mitigations

| Risk | Impact | Mitigation |
|---|---|---|
| Expired TLS root CAs (2021–2022) | HTTPS fails pre-upgrade | Embed Mozilla CAs via `rustls` + `webpki-roots`. |
| Broken host `pacman`/`libalpm.so` | Half-upgraded system | Pure-Rust local DB + `pacman-static` + `state.json`. |
| Running `makepkg`/`paru` as root | Refused or unsafe | Drop privileges to non-root user for AUR/user Flatpak. |
| No systemd PID 1 in containers | `systemctl` fails | Detect `/run/systemd/system`; keep `--root` enable only. |
| Small `/tmp` tmpfs fills up | Downloads fail mid-run | Default temp to `/var/cache/archupgrade/tmp` or `~/tmp`. |
| Upstream Arch News churn | Nightly E2E fails | Use failure as signal to add `arch-news-*.yml` spec. |

### Open Questions to Confirm Before Coding
1. **Binary Name:** Install CLI binary as `archupgrade` (crate/repo `archupgrade-rs`)?
   *(Recommended: binary `archupgrade`, package `archupgrade-rs`.)*
2. **Self-Update Signing:** Is SHA-256 over HTTPS sufficient for `v1.0`, or add Ed25519 signature
   verification (`ed25519-dalek`) on `manifest.json` as follow-up `M8.2`?
3. **Target Architectures:** Confirm `x86_64-unknown-linux-musl` (Tier 1) and
   `aarch64-unknown-linux-musl` (Tier 2).
4. **Distribution Channels:** Include an AUR `archupgrade-bin` `PKGBUILD` template in `M10`?

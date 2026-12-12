# `archupgrade` Specification (`v1.0.0`)

This document defines the `v1.0.0` YAML upgrade specification, CLI interface, exit codes, progress
event protocol, and `winesapos-upgrade.sh` migration mapping for `archupgrade-rs`.

## 1. Top-Level Structure

Every specification file is a YAML mapping with strict field validation (`deny_unknown_fields`).

| Field | Required | Description |
|---|---|---|
| `version` | Yes | SemVer string with major version `1` (e.g., `"1.0.0"`). |
| `vars` | No | Default template variables (`key: value`), overridable via `--var KEY=VALUE`. |
| `includes` | No | Ordered list of local file paths or hash-verified HTTPS specs. |
| `self_update` | No | Optional verified binary self-update manifest check before preflight. |
| `preflight` | No | Root, disk space, connectivity, and package tool resolution rules. |
| `upgrade` | No | Ordered list of `phases` to execute after all included specs. |
| `finalize` | No | Post-upgrade shell/file tasks, cache cleanup, `sync()`, `verify`, and reboot. |

### 1.1 `includes` (Composable DAG)

Included specs run **before** the including spec's phases in topological first-import order. Diamond
dependencies are deduplicated by canonical path or URL. Circular includes fail validation with exit
code `2` and a full cycle trace.

```yaml
includes:
  - "../upstream/arch-base.yml"
  - url: "https://example.org/specs/extra.yml"
    sha256: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
```

Remote includes are rejected when `--offline` is active or when the SHA-256 digest does not match.

### 1.2 Variables & Interpolation (`{{var}}`)

String fields support `{{var_name}}` interpolation. Precedence (highest first):
1. CLI `--var KEY=VALUE`
2. Built-in read-only runtime variables:
   - `archupgrade_bin`: resolved path to the running `archupgrade` binary
   - `arch`: CPU architecture (`x86_64`, `aarch64`)
   - `root`: target `--root` filesystem path
   - `distro`: `ID` from `<root>/etc/os-release`
   - `distro_like`: `ID_LIKE` from `<root>/etc/os-release`
   - `pacman_bin`: resolved `pacman-static` or `pacman` path
   - `aur_bin`: resolved `paru-static`, `paru`, or `yay` path (when available)
3. Spec `vars` defaults (later specs in topological order override earlier defaults)

Pacman `XferCommand` placeholders (`%o`, `%u`) are left untouched. Undefined `{{var}}` references
fail validation with exit code `2`.

### 1.3 `self_update`

```yaml
self_update:
  enabled: true
  manifest_url: "https://github.com/winesapOS/archupgrade-rs/releases/latest/download/manifest.json"
```

When enabled during `apply` (and neither `--dry-run` nor `--offline` is set), `archupgrade` checks
`manifest.json`, verifies the target triple asset's SHA-256 checksum, atomically replaces itself
with `.bak` rollback protection, and exits with code `100` so the caller can re-run the new binary.

### 1.4 `preflight`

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
      path: "/usr/local/bin/pacman-static"
      min_version: "7.0.0"
      bootstrap:
        url: "https://example.org/pacman-static.pkg.tar.zst"
        hash: "<64-hex-sha256>"
        hash-algorithm: "sha256"
    aur:
      prefer:
        - "paru-static"
        - "paru"
        - "yay"
      user: "{{user}}"
```

`pacman_static` resolution priority: `--pacman-bin` -> `tools.pacman_static.path` ->
`/usr/bin/pacman-static` -> `/usr/local/bin/pacman-static` -> optional hash-verified `bootstrap` ->
`/usr/bin/pacman`.

## 2. `when` Conditions

Both phases and individual actions accept an optional `when` condition. All filesystem and ALPM
checks respect `--root` and inspect `<root>/var/lib/pacman/local/*/desc` directly in pure Rust using
Arch's `vercmp` algorithm.

| Condition | Example / Behavior |
|---|---|
| `distro` | Single string or list matched against `os-release` `ID`. |
| `distro_like` | Single string or list matched against `ID` or `ID_LIKE`. |
| `package_installed` | Exact name (`"fatx"`) or regex (`regex: "^electron[0-9]+"`). |
| `package_not_installed` | Negation of `package_installed`. |
| `package_version` | `name`, `op` (`==`, `!=`, `<`, `<=`, `>`, `>=`), `version` (`vercmp`). |
| `file_exists` / `file_not_exists` | Checks path existence under `--root`. |
| `file_contains` / `file_not_contains` | `path`, `pattern`, optional `regex: true` (default `false`). |
| `command_exists` | Searches `PATH` (and `<root>/usr/bin`) for executable. |
| `service_enabled` / `service_active` | Queries systemd unit state (gracefully false without PID 1). |
| `flag` | True if named flag was set via `set_flag` (persists across reboots). |
| `var` | `name` with `eq` and/or `neq`. |
| `command_succeeds` | Runs `/bin/sh -c <cmd>` and checks exit code `0`. |
| `all` / `any` / `not` | Recursive boolean combinators. |

## 3. `upgrade.phases` & Actions

Each phase has a unique `name` within its spec, optional `message`, `when`, `backend`
(`pacman` | `archive` | `aur` | `flatpak` | `none`), `preinstall`, `packages`, `actions`,
`postinstall`, and `reboot: true|false`.

### 3.1 Pinned Archive `packages`

```yaml
packages:
  - name: "chaotic-keyring"
    url: "https://cdn-mirror.chaotic.cx/chaotic-aur/chaotic-keyring.pkg.tar.zst"
    hash: "<sha256-hex>"
    hash-algorithm: "sha256"
```

Supported algorithms: `sha256`, `sha512`, `blake3`. Corrupt downloads are retried and deleted.

### 3.2 Action Reference

| Action | Key Fields | Purpose |
|---|---|---|
| `package_install` | `backend`, `packages`, `needed`, `ask_replace`, `overwrite_glob` | Install packages. |
| `package_remove` | `packages`, `recursive`, `nosave`, `nodeps` (`0`..`2`), `ignore_missing` | Remove packages. |
| `package_replace` | `remove`, `remove_nodeps`, `remove_nosave`, `install_backend`, `install` | Remove & install. |
| `system_upgrade` | `sync_dbs`, `ask_replace`, `retry_with_mirror_refresh`, `retry_overwrite_glob` | Full `-Syu`. |
| `remove_orphans` | `enabled` | Remove unneeded dependency orphans (`-Qtdq`). |
| `pacman_repair` | `only_if_corrupt` | Clear corrupt sync DBs and rebuild (`-Syy`). |
| `refresh_mirrors` | `only_on_sync_failure` | Refresh mirrors via `pacman-mirrors` or `reflector`. |
| `keyring_refresh` | `reinit_gnupg`, `recv_keys`, `lsign_keys`, `populate` | Non-interactive `pacman-key` refresh. |
| `fix_pacman_permissions` | `enabled` | Set `root:alpm` `0775` on Pacman cache/sync dirs. |
| `aur_upgrade` | `retry_overwrite_glob`, `user` | Privilege-dropped `paru`/`yay` AUR upgrade. |
| `flatpak_upgrade` | `system`, `user`, `repair`, `uninstall_unused` | System & user Flatpak repair, update, cleanup. |
| `ini_edit` | `path`, `ops` (key/flag/section ops) | Line-preserving INI editor (`pacman.conf`, GRUB). |
| `text_edit` | `path`, `op`, `pattern`, `line`, `replacement`, `content`, `regex` | Atomic non-INI edits. |
| `file_write` | `path`, `content`, `mode`, `owner` | Atomic file creation/update with mode and owner. |
| `file_remove` | List of paths | Remove files or directories if present. |
| `file_download` | `url`, `path`, `sha256`/`sha512`/`blake3`, `mode` | Hash-verified atomic download. |
| `symlink` | `target`, `link`, `force` | Atomic symlink creation/replacement. |
| `copy` | `from`, `to`, `mode`, `owner` | Atomic file copy with optional mode and owner. |
| `systemd` | `action`, `units`, `ignore_missing` | Container/chroot-safe systemd unit operations. |
| `set_flag` | Flag name string | Persist cross-phase flag in `state.json`. |
| `shell` | String or mapping (`command`, `as_user`, `ignore_errors`) | Run shell command with env vars. |

`ini_edit` supports `set_key` (`no_spaces`), `enable_flag`, `disable_flag`, `delete_key`,
`delete_section`, `rename_section`, and `ensure_section` (`before`/`after`). `text_edit` supports
`ensure_line`, `remove_lines`, `replace_regex`, and `write_if_not_matching`.

Shell actions receive `ARCHUPGRADE_BIN`, `ARCHUPGRADE_ROOT`, `ARCHUPGRADE_DISTRO`,
`ARCHUPGRADE_PACMAN`, `ARCHUPGRADE_AUR` (if resolved), and `ARCHUPGRADE_PHASE`.

## 4. `finalize` & `verify`

```yaml
finalize:
  shell:
    - "mkinitcpio -P"
  file_write: []
  file_remove: []
  clean_caches: false
  sync: true
  verify:
    pacman_up_to_date: true
    aur_up_to_date: true
    connectivity: true
    assertions:
      - file_exists: "/boot/grub/grub.cfg"
  reboot: false
```

`verify` checks Pacman sync DB health, `pacman -Sup`, AUR `-Qua`, connectivity, and declarative
`assertions`. Any failed check marks the run failed and exits with code `4`.

## 5. CLI Reference & Exit Codes

### Subcommands
- `archupgrade apply <spec>` — run preflight, phases, finalize, and verify (`--dry-run`, `--resume`,
  `--fresh`, `--offline`, `--no-reboot`, `--root`, `--temp-dir`, `--log-file`, `--pacman-bin`).
- `archupgrade validate <spec>` — load includes, interpolate variables, and validate schema.
- `archupgrade plan <spec>` — print resolved specs and phases in topological execution order.
- `archupgrade status` — display persisted `state.json` (`--progress-format human|json`).
- `archupgrade download <url>` — built-in `curl-static` and Pacman `XferCommand` replacement (`-o`,
  `--output-dir`, `-C`, `--retry`, `--retry-delay`, `--connect-timeout`, `--timeout`,
  `--sha256`/`--sha512`/`--blake3`).
- `archupgrade ini <get|set|del|rename-section|ensure-section>` — built-in `crudini` replacement
  supporting sectionless `""` mode and `--no-spaces`.
- `archupgrade self-update` — check or apply verified release updates (`--manifest-url`,
  `--check-only`, `--auto-reexec`).

### Locked-Client Symlink Guard

If `archupgrade` is invoked via a symlink named `pacman`, `pacman-static`, `paru`, `paru-static`,
`yay`, or `pamac`, it prints a notice directing users to `archupgrade status` / `archupgrade apply`
and exits with code `3`.

### Exit Codes

| Code | Meaning |
|---|---|
| `0` | Success (or up-to-date for `self-update`). |
| `1` | Fatal runtime, I/O, network, or subprocess error. |
| `2` | CLI argument or YAML specification validation error. |
| `3` | Preflight failure (not root, offline, low space, lock held, or locked-client guard). |
| `4` | Partial failure or post-upgrade `verify` check failed. |
| `100` | Self-update applied; caller should re-run `archupgrade`. |
| `101` | Reboot required after a `reboot: true` phase or `finalize.reboot: true`. |

## 6. Progress JSONL Schema & `kdialog` Wrapper Example

With `--progress-format json` (or `--progress-hook <cmd>`), `archupgrade` emits one JSON object per
line:

```json
{"event":"phase_start","phase":"arch-base::full-system-upgrade","current":7,"total":8,"message":"Upgrading..."}
```

Event types: `phase_start`, `phase_done`, `step`, `warning`, `error`, `complete`.

### Example `kdialog` Bridge (`--progress-format json`)

```bash
#!/usr/bin/env bash
set -euo pipefail

DBUS_REF=$(kdialog --progressbar "Starting system upgrade..." 100)
qdbus ${DBUS_REF} showCancelButton false >/dev/null

archupgrade --progress-format json apply /etc/archupgrade/winesapos-style.yml | \
while IFS= read -r line; do
  current=$(printf '%s\n' "${line}" | sed -n 's/.*"current":\([0-9]*\).*/\1/p')
  total=$(printf '%s\n' "${line}" | sed -n 's/.*"total":\([0-9]*\).*/\1/p')
  msg=$(printf '%s\n' "${line}" | sed -n 's/.*"message":"\([^"]*\)".*/\1/p')
  if [ -n "${current}" ] && [ -n "${total}" ] && [ "${total}" -gt 0 ]; then
    pct=$(( current * 100 / total ))
    qdbus ${DBUS_REF} Set "" value "${pct}" >/dev/null || true
  fi
  if [ -n "${msg}" ]; then
    qdbus ${DBUS_REF} setLabelText "${msg}" >/dev/null || true
  fi
done

qdbus ${DBUS_REF} close >/dev/null || true
```

## 7. `winesapos-upgrade.sh` Parity Mapping

| `winesapos-upgrade.sh` Feature | `archupgrade-rs` Replacement |
|---|---|
| `curl-static` downloads & Pacman `XferCommand` | `archupgrade download` + `file_download` (`rustls` + embedded CAs) |
| Python `crudini` edits on `pacman.conf` & GRUB | `archupgrade ini` + `ini_edit` (`section: ""`, `no_spaces: true`) |
| `grep`/`sed` edits on `gai.conf` & `fstab` | `text_edit` (`ensure_line`, `remove_lines`, `replace_regex`) |
| `pacman -Q` / `vercmp` checks | Pure-Rust ALPM DB reader + `vercmp` (`package_installed`, `package_version`) |
| `fatx` pre-upgrade removal & reinstall | Cross-phase persistent `set_flag` + `when: flag` |
| `pacman-static` & Pacman 6.1/7.0 fixes | `preflight.tools.pacman_static` + `arch-news-pacman7.yml` |
| Corrupt DB, mirrors, keyrings, perms | `pacman_repair`, `refresh_mirrors`, `keyring_refresh`, perms fix |
| `paru`/`yay` AUR & Flatpak upgrades | `aur_upgrade` (non-root privilege drop) + `flatpak_upgrade` |
| `OLD`/`NEW PACKAGES` & verification | Automatic snapshots + `finalize.verify` (exit `4` on failure) |
| Script self-upgrade before running | `self_update` manifest check + atomic `.bak` swap (exit `100`) |
| `kdialog` GUI progress bars | `--progress-format json` / `--progress-hook` external bridge |

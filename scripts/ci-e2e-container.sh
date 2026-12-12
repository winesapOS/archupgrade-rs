#!/usr/bin/env bash
set -euo pipefail

if [ "$#" -lt 2 ]; then
  echo "Usage: $0 <snapshot|latest> <archupgrade-bin> [spec-rel-path] [log-dir]" >&2
  exit 2
fi

SNAPSHOT="$1"
BIN_PATH="$(readlink -f "$2")"
SPEC_REL="${3:-specs/upstream/arch-base.yml}"
LOG_DIR="${4:-${HOME}/tmp/archupgrade-e2e-${SNAPSHOT}}"
REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
WORK_DIR="${HOME}/tmp/archupgrade-rootfs-${SNAPSHOT}-$$"
IMAGE_TAG="archupgrade-e2e:${SNAPSHOT}"

mkdir -p "${LOG_DIR}"
LOG_DIR="$(readlink -f "${LOG_DIR}")"

cleanup() {
  if [ "${SNAPSHOT}" != "latest" ]; then
    docker rmi -f "${IMAGE_TAG}" >/dev/null 2>&1 || true
    rm -rf "${WORK_DIR}" || true
  fi
}
trap cleanup EXIT

run_upgrade_in_container() {
  local image="$1"
  echo "=== Running archupgrade E2E inside ${image} (spec: ${SPEC_REL}) ==="
  docker run --rm \
    -v "${BIN_PATH}:/usr/local/bin/archupgrade:ro" \
    -v "${REPO_ROOT}/specs:/work/specs:ro" \
    -v "${LOG_DIR}:/logs" \
    "${image}" \
    /bin/bash -euo pipefail -c '
      printf "Server = https://geo.mirror.pkgbuild.com/\$repo/os/\$arch\n" > /etc/pacman.d/mirrorlist
      /usr/local/bin/archupgrade --version
      /usr/local/bin/archupgrade \
        --log-file /logs/upgrade.log \
        --progress-format json \
        apply "/work/'"${SPEC_REL}"'" | tee /logs/progress.jsonl
      /usr/local/bin/archupgrade status | tee /logs/status.txt
      grep -q "Status: completed" /logs/status.txt
      pending="$(pacman -Sup --print-format "%n" 2>/dev/null || true)"
      if [ -n "${pending}" ]; then
        echo "ERROR: pending pacman updates remain: ${pending}" >&2
        exit 1
      fi
      echo "E2E upgrade completed cleanly with zero pending updates."
    '
}

if [ "${SNAPSHOT}" = "latest" ]; then
  docker pull archlinux:latest
  run_upgrade_in_container "archlinux:latest"
  exit 0
fi

if ! [[ "${SNAPSHOT}" =~ ^[0-9]{4}-[0-9]{2}-[0-9]{2}$ ]]; then
  echo "ERROR: snapshot must be 'latest' or YYYY-MM-DD, got '${SNAPSHOT}'" >&2
  exit 2
fi

YEAR="${SNAPSHOT:0:4}"
MONTH="${SNAPSHOT:5:2}"
DAY="${SNAPSHOT:8:2}"
ARCHIVE_URL="https://archive.archlinux.org/repos/${YEAR}/${MONTH}/${DAY}/\$repo/os/\$arch"
INCLUDE_COMMUNITY="false"
if [[ "${SNAPSHOT}" < "2023-05-21" ]]; then
  INCLUDE_COMMUNITY="true"
fi

mkdir -p "${WORK_DIR}/rootfs"
echo "=== Bootstrapping historical Arch rootfs for ${SNAPSHOT} ==="
docker pull archlinux:latest
docker run --rm \
  -v "${WORK_DIR}:/stage" \
  -e "ARCHIVE_URL=${ARCHIVE_URL}" \
  -e "INCLUDE_COMMUNITY=${INCLUDE_COMMUNITY}" \
  archlinux:latest \
  /bin/bash -euo pipefail -c '
    mkdir -p /stage/rootfs/var/lib/pacman /stage/rootfs/var/cache/pacman/pkg
    cat > /stage/bootstrap-pacman.conf <<EOF
[options]
HoldPkg = pacman glibc
Architecture = auto
SigLevel = Never
[core]
Server = ${ARCHIVE_URL}
[extra]
Server = ${ARCHIVE_URL}
EOF
    if [ "${INCLUDE_COMMUNITY}" = "true" ]; then
      printf "[community]\nServer = %s\n" "${ARCHIVE_URL}" >> /stage/bootstrap-pacman.conf
    fi

    pacman --root /stage/rootfs \
      --dbpath /stage/rootfs/var/lib/pacman \
      --cachedir /stage/rootfs/var/cache/pacman/pkg \
      --config /stage/bootstrap-pacman.conf \
      -Syy --noconfirm base

    cat > /stage/rootfs/etc/pacman.conf <<EOF
[options]
HoldPkg = pacman glibc
Architecture = auto
SigLevel = Required DatabaseOptional
LocalFileSigLevel = Optional
[core]
Include = /etc/pacman.d/mirrorlist
[extra]
Include = /etc/pacman.d/mirrorlist
EOF
    if [ "${INCLUDE_COMMUNITY}" = "true" ]; then
      printf "[community]\nInclude = /etc/pacman.d/mirrorlist\n" >> /stage/rootfs/etc/pacman.conf
    fi

    mkdir -p /stage/rootfs/etc/pacman.d/gnupg
    pacman-key --gpgdir /stage/rootfs/etc/pacman.d/gnupg --init
    if [ -f /stage/rootfs/usr/share/pacman/keyrings/archlinux.gpg ]; then
      pacman-key --gpgdir /stage/rootfs/etc/pacman.d/gnupg \
        --populate-from /stage/rootfs/usr/share/pacman/keyrings \
        --populate archlinux
    fi
    tar -C /stage/rootfs -cf /stage/rootfs.tar .
  '

docker import "${WORK_DIR}/rootfs.tar" "${IMAGE_TAG}" >/dev/null
run_upgrade_in_container "${IMAGE_TAG}"

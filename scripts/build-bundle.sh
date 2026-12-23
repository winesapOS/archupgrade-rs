#!/usr/bin/env bash
set -euo pipefail

if [ "$#" -lt 2 ]; then
  echo "Usage: $0 <archupgrade-bin> <output-tar-xz> [target-triple]" >&2
  exit 2
fi

ARCHUPGRADE_BIN="$(readlink -f "$1")"
OUTPUT_TAR="$2"
TARGET="${3:-x86_64-unknown-linux-musl}"
REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"

if [ "${TARGET}" != "x86_64-unknown-linux-musl" ]; then
  echo "ERROR: pinned winesapOS 4.5.0 pacman-static bundle only supports x86_64-unknown-linux-musl" >&2
  exit 2
fi

PACMAN_STATIC_URL="https://winesapos.lukeshort.cloud/repo/winesapos-4.5.0/x86_64"
PACMAN_STATIC_PKG="pacman-static-7.1.0.r7.gb9f7d4a-4-x86_64.pkg.tar.xz"
PACMAN_STATIC_SHA256="093a250467a4390fd89f7867b1250e667b9fb6b8d70040769caf5dd4c191a37e"

WORK_DIR="${HOME}/tmp/archupgrade-bundle-$$"
BUNDLE_NAME="archupgrade-bundle-${TARGET}"
STAGE_DIR="${WORK_DIR}/${BUNDLE_NAME}"
trap 'rm -rf "${WORK_DIR}"' EXIT

mkdir -p "${STAGE_DIR}/specs/profiles" "${WORK_DIR}/pkg" "$(dirname "${OUTPUT_TAR}")"
cp "${ARCHUPGRADE_BIN}" "${STAGE_DIR}/archupgrade"
chmod 0755 "${STAGE_DIR}/archupgrade"

PKG_PATH="${WORK_DIR}/${PACMAN_STATIC_PKG}"
"${ARCHUPGRADE_BIN}" download \
  --retry 5 \
  --retry-delay 2 \
  --sha256 "${PACMAN_STATIC_SHA256}" \
  -o "${PKG_PATH}" \
  "${PACMAN_STATIC_URL}/${PACMAN_STATIC_PKG}"

tar -xJf "${PKG_PATH}" -C "${WORK_DIR}/pkg" usr/bin/
for bin in pacman-static pacman-conf-static testpkg-static vercmp-static; do
  cp "${WORK_DIR}/pkg/usr/bin/${bin}" "${STAGE_DIR}/${bin}"
  chmod 0755 "${STAGE_DIR}/${bin}"
done

cp -a "${REPO_ROOT}/specs/upstream" "${STAGE_DIR}/specs/upstream"
cp -a "${REPO_ROOT}/specs/profiles/winesapos" "${STAGE_DIR}/specs/profiles/winesapos"

tar -C "${WORK_DIR}" -cJf "${OUTPUT_TAR}" "${BUNDLE_NAME}"
echo "Built companion bundle: ${OUTPUT_TAR}"

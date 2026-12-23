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
  echo "ERROR: pinned winesapOS 4.6.0 static bundle only supports x86_64-unknown-linux-musl" >&2
  exit 2
fi

WINESAPOS_REPO_URL="https://winesapos.lukeshort.cloud/repo/winesapos-4.6.0/x86_64"
PACMAN_STATIC_PKG="pacman-static-7.1.0.r9.g54d9411-15-x86_64.pkg.tar.xz"
PACMAN_STATIC_SHA256="92c0c1284e8ee5fd13b78a96893aa172f6b8f94d39f077814fd0eca1125e7a90"
PARU_STATIC_PKG="paru-static-2.2.0-8-x86_64.pkg.tar.zst"
PARU_STATIC_SHA256="02e9b1a810fd1d700dfbc3053a12724fa6a54f410ccff2df13dba6562ea8d4b9"

WORK_DIR="${HOME}/tmp/archupgrade-bundle-$$"
BUNDLE_NAME="archupgrade-bundle-${TARGET}"
STAGE_DIR="${WORK_DIR}/${BUNDLE_NAME}"
trap 'rm -rf "${WORK_DIR}"' EXIT

mkdir -p "${STAGE_DIR}/specs/profiles" "${WORK_DIR}/pacman-pkg" "${WORK_DIR}/paru-pkg" "$(dirname "${OUTPUT_TAR}")"
cp "${ARCHUPGRADE_BIN}" "${STAGE_DIR}/archupgrade"
chmod 0755 "${STAGE_DIR}/archupgrade"

PACMAN_PKG_PATH="${WORK_DIR}/${PACMAN_STATIC_PKG}"
"${ARCHUPGRADE_BIN}" download \
  --retry 5 \
  --retry-delay 2 \
  --sha256 "${PACMAN_STATIC_SHA256}" \
  -o "${PACMAN_PKG_PATH}" \
  "${WINESAPOS_REPO_URL}/${PACMAN_STATIC_PKG}"

tar -xJf "${PACMAN_PKG_PATH}" -C "${WORK_DIR}/pacman-pkg" usr/bin/
for bin in pacman-static pacman-conf-static testpkg-static vercmp-static; do
  cp "${WORK_DIR}/pacman-pkg/usr/bin/${bin}" "${STAGE_DIR}/${bin}"
  chmod 0755 "${STAGE_DIR}/${bin}"
done

PARU_PKG_PATH="${WORK_DIR}/${PARU_STATIC_PKG}"
"${ARCHUPGRADE_BIN}" download \
  --retry 5 \
  --retry-delay 2 \
  --sha256 "${PARU_STATIC_SHA256}" \
  -o "${PARU_PKG_PATH}" \
  "${WINESAPOS_REPO_URL}/${PARU_STATIC_PKG}"

tar --zstd -xf "${PARU_PKG_PATH}" -C "${WORK_DIR}/paru-pkg" usr/bin/paru-static
cp "${WORK_DIR}/paru-pkg/usr/bin/paru-static" "${STAGE_DIR}/paru-static"
chmod 0755 "${STAGE_DIR}/paru-static"

cp -a "${REPO_ROOT}/specs/upstream" "${STAGE_DIR}/specs/upstream"
cp -a "${REPO_ROOT}/specs/profiles/winesapos" "${STAGE_DIR}/specs/profiles/winesapos"

tar -C "${WORK_DIR}" -cJf "${OUTPUT_TAR}" "${BUNDLE_NAME}"
echo "Built companion bundle: ${OUTPUT_TAR}"

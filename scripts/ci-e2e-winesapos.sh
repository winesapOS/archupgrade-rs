#!/usr/bin/env bash
set -euo pipefail

if [ "$#" -lt 2 ]; then
  echo "Usage: $0 <winesapos-version> <archupgrade-bin> [log-dir]" >&2
  exit 2
fi

VERSION="$1"
BIN_PATH="$(readlink -f "$2")"
LOG_DIR="${3:-${HOME}/tmp/archupgrade-winesapos-${VERSION}}"
REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
IMAGE="quay.io/lukeshortcloud/winesapos:${VERSION}"

USER_NAME="winesap"
if [ "${VERSION}" = "2.2.0" ]; then
  USER_NAME="stick"
fi

mkdir -p "${LOG_DIR}"
chmod 0777 "${LOG_DIR}"
LOG_DIR="$(readlink -f "${LOG_DIR}")"

echo "=== Running archupgrade winesapOS E2E on ${IMAGE} (user: ${USER_NAME}) ==="
docker pull "${IMAGE}"

set +e
# Use a non-overlay volume for /var/lib/flatpak so ostree hardlinks/renames do not hit EXDEV.
docker run --rm \
  --privileged=true \
  -v "${BIN_PATH}:/usr/local/bin/archupgrade:ro" \
  -v "${REPO_ROOT}/specs:/work/specs:ro" \
  -v "${LOG_DIR}:/output" \
  -v /var/lib/flatpak \
  -e "WINESAPOS_USER_NAME=${USER_NAME}" \
  "${IMAGE}" \
  /bin/bash -c '
    set -uo pipefail
    mkdir -p /var/cache/archupgrade
    /usr/local/bin/archupgrade --version
    /usr/local/bin/archupgrade \
      --var "user=${WINESAPOS_USER_NAME}" \
      --log-file /output/upgrade.log \
      --progress-format json \
      apply /work/specs/profiles/winesapos/winesapos-upgrade.yml \
      | tee /output/progress.jsonl
    rc=${PIPESTATUS[0]}
    echo "${rc}" > /output/exit-code.txt
    /usr/local/bin/archupgrade status | tee /output/status.txt || true
    cp -a /var/lib/archupgrade/state.json /output/state.json 2>/dev/null || true
    exit "${rc}"
  '
docker_rc=$?
set -e

if [ -f "${LOG_DIR}/exit-code.txt" ]; then
  exit_code="$(cat "${LOG_DIR}/exit-code.txt")"
else
  exit_code="${docker_rc}"
fi

echo "=== winesapOS ${VERSION} upgrade exited with code ${exit_code} ==="
exit "${exit_code}"

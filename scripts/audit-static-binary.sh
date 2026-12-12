#!/usr/bin/env bash
set -euo pipefail

if [[ $# -ne 1 ]]; then
    echo "usage: $0 <path-to-binary>" >&2
    exit 2
fi

BIN="$1"

if [[ ! -f "${BIN}" ]]; then
    echo "error: binary not found: ${BIN}" >&2
    exit 1
fi

FILE_INFO="$(file "${BIN}")"
echo "${FILE_INFO}"
if ! echo "${FILE_INFO}" | grep -Eq 'static(ally|-pie)? linked'; then
    echo "error: binary is not statically linked" >&2
    exit 1
fi

if readelf -l "${BIN}" | grep -q 'INTERP'; then
    echo "error: binary requests a dynamic ELF interpreter (INTERP)" >&2
    exit 1
fi

if readelf -d "${BIN}" | grep -q '(NEEDED)'; then
    echo "error: binary has dynamic NEEDED shared library dependencies" >&2
    readelf -d "${BIN}" >&2
    exit 1
fi

if readelf --dyn-syms "${BIN}" | grep -q 'GLIBC_'; then
    echo "error: binary references GLIBC versioned symbols" >&2
    readelf --dyn-syms "${BIN}" >&2
    exit 1
fi

echo "Static linkage audit passed for ${BIN}"

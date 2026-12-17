#!/usr/bin/env bash
#
# Sign or verify a DuckDB extension binary the way DuckDB v2.0.1 does it.
#
# This mirrors the two things DuckDB itself uses at install and load time:
#
#   1. The hash. Everything before the last 256 bytes is split into 1 MiB
#      chunks, each chunk is SHA-256 hashed, and the 32-byte digests are
#      concatenated and hashed again. `sha256sum` of the whole file is a
#      different value and DuckDB never uses it.
#      Reference: duckdb/duckdb v2.0.1 scripts/compute-extension-hash.sh and
#      src/main/extension/extension_load.cpp (InitializeAncillaryData,
#      ComputeFinalHash).
#
#   2. The signature. RSA-2048 over that 32-byte hash with
#      `openssl pkeyutl -sign -pkeyopt digest:sha256`, stored in the last 256
#      bytes of the file. The build leaves those bytes zero, so re-signing an
#      existing binary never needs a rebuild.
#
# Do not run `strip` on a .duckdb_extension after the footer is appended: the
# footer is the last 512 bytes of the file and strip rewrites the binary.
#
# Usage:
#   scripts/sign-extension.sh sign <extension> <private-key.pem> [output]
#   scripts/sign-extension.sh verify <extension> <public-key.pem>
#   scripts/sign-extension.sh hash <extension>
#   scripts/sign-extension.sh fingerprint <public-key.pem>
#
# `sign` writes `output` (default: in place) and verifies the result with the
# public half of the private key before returning. `hash` prints the two-level
# hash of a file as hex; pass a signed extension, its last 256 bytes are ignored.

set -euo pipefail

CHUNK_SIZE=1048576
SIGNATURE_SIZE=256

usage() {
	cat >&2 <<'EOF'
usage:
  scripts/sign-extension.sh sign <extension> <private-key.pem> [output]
  scripts/sign-extension.sh verify <extension> <public-key.pem>
  scripts/sign-extension.sh hash <extension>
  scripts/sign-extension.sh fingerprint <public-key.pem>
EOF
	exit 64
}

die() {
	echo "error: $*" >&2
	exit 1
}

need() {
	command -v "$1" >/dev/null 2>&1 || die "missing required command: $1"
}

# Print the SHA-256 fingerprint of an RSA public key: the digest of its DER
# encoding. `CREATE EXTENSION REPOSITORY` prints the same value as sha256:<hex>.
fingerprint() {
	openssl pkey -pubin -in "$1" -outform DER | openssl dgst -sha256 -binary |
		od -An -v -tx1 | tr -d ' \n'
}

# Write the two-level hash of <body> (a file with no signature) to <out>.
two_level_hash() {
	local body=$1
	local out_file=$2
	local work_dir=$3
	local chunk
	split -b "$CHUNK_SIZE" "$body" "$work_dir/chunk_"
	: >"$work_dir/digests"
	for chunk in "$work_dir"/chunk_*; do
		openssl dgst -binary -sha256 "$chunk" >>"$work_dir/digests"
	done
	openssl dgst -binary -sha256 "$work_dir/digests" >"$out_file"
}

# Copy everything before the signature to <body>, and the signature to <sig>.
split_signature() {
	local input=$1
	local body=$2
	local sig=$3
	local size
	size=$(wc -c <"$input" | tr -d ' ')
	[ "$size" -ge $((SIGNATURE_SIZE + 256)) ] ||
		die "$input is only $size bytes; a DuckDB extension needs at least 512"
	head -c "$((size - SIGNATURE_SIZE))" "$input" >"$body"
	tail -c "$SIGNATURE_SIZE" "$input" >"$sig"
}

cmd=${1:-}
[ -n "$cmd" ] || usage

case "$cmd" in
sign)
	[ $# -ge 3 ] && [ $# -le 4 ] || usage
	ext=$2
	key=$3
	out=${4:-$ext}
	[ -f "$ext" ] || die "no such file: $ext"
	[ -f "$key" ] || die "no such key: $key"
	need openssl
	need split
	need od

	work=$(mktemp -d "${TMPDIR:-/tmp}/duckdb-ext-sign.XXXXXX")
	trap 'rm -rf "$work"' EXIT

	# The slot is 256 bytes, so the key must be exactly 2048 bits.
	openssl pkey -in "$key" -pubout -out "$work/public.pem" 2>/dev/null ||
		die "$key is not a usable private key"
	bits=$(openssl pkey -pubin -in "$work/public.pem" -text -noout |
		sed -n 's/^Public-Key: (\([0-9]*\) bit)/\1/p')
	[ "$bits" = "2048" ] || die "$key is ${bits:-not an RSA} bits; DuckDB requires exactly 2048"

	split_signature "$ext" "$work/body" "$work/old-signature"
	two_level_hash "$work/body" "$work/hash" "$work"

	openssl pkeyutl -sign -in "$work/hash" -inkey "$key" \
		-pkeyopt digest:sha256 -out "$work/signature"
	[ "$(wc -c <"$work/signature" | tr -d ' ')" = "$SIGNATURE_SIZE" ] ||
		die "openssl produced a signature that is not $SIGNATURE_SIZE bytes"

	cat "$work/body" "$work/signature" >"$out.tmp.$$"
	mv "$out.tmp.$$" "$out"

	printf 'signed:      %s\n' "$out"
	printf 'hash:        %s\n' "$(od -An -v -tx1 <"$work/hash" | tr -d ' \n')"
	printf 'key:         sha256:%s\n' "$(fingerprint "$work/public.pem")"

	# Never hand back a signature this key does not verify.
	openssl pkeyutl -verify -pubin -inkey "$work/public.pem" \
		-in "$work/hash" -sigfile "$work/signature" -pkeyopt digest:sha256 >/dev/null ||
		die "the produced signature does not verify with the public key"
	;;
verify)
	[ $# -eq 3 ] || usage
	ext=$2
	pub=$3
	[ -f "$ext" ] || die "no such file: $ext"
	[ -f "$pub" ] || die "no such key: $pub"
	need openssl

	work=$(mktemp -d "${TMPDIR:-/tmp}/duckdb-ext-verify.XXXXXX")
	trap 'rm -rf "$work"' EXIT

	split_signature "$ext" "$work/body" "$work/signature"
	two_level_hash "$work/body" "$work/hash" "$work"

	openssl pkeyutl -verify -pubin -inkey "$pub" -sigfile "$work/signature" \
		-in "$work/hash" -pkeyopt digest:sha256 >/dev/null ||
		die "signature is invalid for this file and key"

	printf 'verify:      OK\n'
	printf 'hash:        %s\n' "$(od -An -v -tx1 <"$work/hash" | tr -d ' \n')"
	printf 'key:         sha256:%s\n' "$(fingerprint "$pub")"
	;;
hash)
	[ $# -eq 2 ] || usage
	ext=$2
	[ -f "$ext" ] || die "no such file: $ext"
	need openssl
	need split
	work=$(mktemp -d "${TMPDIR:-/tmp}/duckdb-ext-hash.XXXXXX")
	trap 'rm -rf "$work"' EXIT
	split_signature "$ext" "$work/body" "$work/signature"
	two_level_hash "$work/body" "$work/hash" "$work"
	od -An -v -tx1 <"$work/hash" | tr -d ' \n'
	echo
	;;
fingerprint)
	[ $# -eq 2 ] || usage
	[ -f "$2" ] || die "no such key: $2"
	need openssl
	printf 'sha256:%s\n' "$(fingerprint "$2")"
	;;
*)
	usage
	;;
esac

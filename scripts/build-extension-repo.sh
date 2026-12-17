#!/usr/bin/env bash
#
# Build the static file tree DuckDB v2.0 requests from a custom extension
# repository. No index, no server logic: a prefix plus these paths.
#
#   <prefix>/<duckdb_version>/<platform>/<name>.duckdb_extension.gz
#   <prefix>/<name>/<extension_version>/<duckdb_version>/<platform>/<name>.duckdb_extension.gz
#   <prefix>/.well-known/duckdb-extension-repo.json
#
# The third path is only requested by
# `INSTALL <name> FROM repo VERSION '<extension_version>'`.
#
# Do not set Content-Encoding on the .gz objects. DuckDB detects gzip from the
# file bytes (GZipFileSystem::CheckIsZip) and the header only makes the object
# look double-encoded to other tools.
#
# Usage:
#   scripts/build-extension-repo.sh <signed.duckdb_extension> <output-dir> <public-key.pem>...
#
# The extension name, DuckDB version, platform and ABI are read from the 512-byte
# footer, never passed in. Set EXTENSION_VERSION to the release tag to use it in
# the versioned path; otherwise the version recorded in the footer is used.
# Set REPOSITORY_URL to the public HTTPS prefix (no trailing slash) written to
# the metadata file; host-based registration requires it in DuckDB 2.0.1.
#
# Every signature is verified against one of the public keys before anything is
# written, so a build signed with a different key never reaches the tree.
#
# The tree is written to <output-dir> for exactly one platform. Run the script
# once per built platform, into the same directory, then upload the directory.

set -euo pipefail

FOOTER_SIZE=512
SIGNATURE_SIZE=256
SCRIPT_DIR=$(cd "$(dirname "$0")" && pwd)

usage() {
	cat >&2 <<'EOF'
usage: scripts/build-extension-repo.sh <signed.duckdb_extension> <output-dir> <public-key.pem>...
EOF
	exit 64
}

die() {
	echo "error: $*" >&2
	exit 1
}

[ $# -ge 3 ] || usage
extension=$1
out_dir=$2
shift 2

[ -f "$extension" ] || die "no such file: $extension"
for key in "$@"; do
	[ -f "$key" ] || die "no such public key: $key"
done

repository_url=${REPOSITORY_URL:-}
if [ -n "$repository_url" ]; then
	case "$repository_url" in
	https://*) ;;
	*) die "REPOSITORY_URL must start with https://" ;;
	esac
	case "$repository_url" in
	*/) die "REPOSITORY_URL must not end with a slash" ;;
	esac
	case "$repository_url" in
	*[!A-Za-z0-9._~:/@%+=,-]*) die "REPOSITORY_URL contains unsupported characters" ;;
	esac
fi

check_segment() {
	label=$1
	value=$2
	[ -n "$value" ] || die "$label is empty"
	case "$value" in
	*/* | *\\* | *..* | *' '* | *'"'* | *"'"* | *$'\t'*)
		die "$label '$value' contains unsupported characters"
		;;
	esac
}

verified=0
for key in "$@"; do
	if bash "$SCRIPT_DIR/sign-extension.sh" verify "$extension" "$key" >/dev/null 2>&1; then
		verified=1
		break
	fi
done
[ "$verified" = 1 ] ||
	die "the signature on $extension does not verify with any provided public key"

name=$(basename "$extension")
name=${name%.duckdb_extension}
[ "$name" != "$(basename "$extension")" ] ||
	die "$extension must end in .duckdb_extension"

size=$(wc -c <"$extension" | tr -d ' ')
[ "$size" -ge "$FOOTER_SIZE" ] ||
	die "$extension is only $size bytes; a signed extension is at least 512"

# A build that was never signed leaves 256 zero bytes at the end. Refuse it
# instead of publishing a file every client will reject.
signature_hex=$(tail -c "$SIGNATURE_SIZE" "$extension" | od -An -v -tx1 | tr -d ' \n')
case "$signature_hex" in
*[!0]*) ;;
*) die "the last 256 bytes are all zero: sign $extension first" ;;
esac

work=$(mktemp -d "${TMPDIR:-/tmp}/duckdb-ext-repo.XXXXXX")
trap 'rm -rf "$work"' EXIT

tail -c "$FOOTER_SIZE" "$extension" | head -c $((FOOTER_SIZE - SIGNATURE_SIZE)) >"$work/footer"

read_field() {
	dd if="$work/footer" bs=1 skip="$1" count=32 2>/dev/null | tr -d '\000'
}

abi=$(read_field 96)
ext_version=$(read_field 128)
duckdb_version=$(read_field 160)
platform=$(read_field 192)
magic=$(read_field 224)

[ -n "$abi" ] && [ -n "$ext_version" ] && [ -n "$duckdb_version" ] && [ -n "$platform" ] ||
	die "$extension has no readable footer; is it a DuckDB extension?"
[ "$magic" = "4" ] || die "$extension has footer magic '$magic', expected '4'"

: "${EXTENSION_VERSION:=$ext_version}"
[ -n "$EXTENSION_VERSION" ] ||
	die "$extension has no extension version in its footer; set EXTENSION_VERSION"
check_segment "EXTENSION_VERSION" "$EXTENSION_VERSION"
check_segment "extension name" "$name"
check_segment "duckdb version" "$duckdb_version"
check_segment "platform" "$platform"
case "$name" in
*[!A-Za-z0-9._-]*) die "extension name '$name' contains unsupported characters" ;;
esac
case "$duckdb_version$platform" in
*[!A-Za-z0-9._+-]*) die "footer version or platform contains unsupported characters" ;;
esac

case "$abi" in
CPP | C_STRUCT_UNSTABLE)
	cat >&2 <<EOF
note: ABI is $abi, so this binary loads only in DuckDB $duckdb_version.
      Every DuckDB release needs a rebuild and a re-signature.
EOF
	;;
C_STRUCT) ;;
*) die "unknown ABI type '$abi' in the footer of $extension" ;;
esac

latest_dir="$out_dir/$duckdb_version/$platform"
versioned_dir="$out_dir/$name/$EXTENSION_VERSION/$duckdb_version/$platform"
mkdir -p "$latest_dir" "$versioned_dir" "$out_dir/.well-known"

# gzip -n keeps the timestamp out of the header, so the same input gives the
# same bytes. DuckDB decompresses from the file contents.
gzip -9 -n -c "$extension" >"$latest_dir/$name.duckdb_extension.gz"
cp "$latest_dir/$name.duckdb_extension.gz" "$versioned_dir/$name.duckdb_extension.gz"

# .well-known/duckdb-extension-repo.json is read when a client runs
# CREATE EXTENSION REPOSITORY without USING PUBLIC KEYS. Publish every key a
# client may pin, including the reserve key, so rotation needs no re-upload.
# version 1 and repository_url follow the DuckDB 2.0.1 metadata format; a
# prefix registration reads signature_keys, and host registration also needs
# repository_url.
{
	printf '{\n  "version": 1,\n'
	if [ -n "$repository_url" ]; then
		printf '  "repository_url": "%s",\n' "$repository_url"
	fi
	printf '  "signature_keys": [\n'
	first=1
	for key in "$@"; do
		[ "$first" = 1 ] || printf ',\n'
		first=0
		printf '    "'
		tr -d '\r' <"$key" | while IFS= read -r line || [ -n "$line" ]; do
			line=$(printf '%s' "$line" | sed 's/\\/\\\\/g; s/"/\\"/g')
			printf '%s\\n' "$line"
		done
		printf '"'
	done
	printf '\n  ]\n}\n'
} >"$out_dir/.well-known/duckdb-extension-repo.json"

printf 'abi:         %s\n' "$abi"
printf 'duckdb:      %s\n' "$duckdb_version"
printf 'platform:    %s\n' "$platform"
printf 'extension:   %s %s\n' "$name" "$EXTENSION_VERSION"
if [ -n "$repository_url" ]; then
	printf 'repository:  %s\n' "$repository_url"
fi
printf 'tree:\n'
(
	cd "$out_dir"
	find . -type f | sed 's|^\./||' | sort | sed 's/^/  /'
)

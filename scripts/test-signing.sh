#!/usr/bin/env bash
#
# Self-check for scripts/sign-extension.sh and scripts/build-extension-repo.sh.
# Builds a synthetic extension with a valid footer, signs it, and asserts the
# behaviour the release depends on. No DuckDB and no network needed.

set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/duckdb-ext-test.XXXXXX")
trap 'rm -rf "$work"' EXIT

pass() { printf 'ok: %s\n' "$1"; }
fail() {
	printf 'FAIL: %s\n' "$1" >&2
	exit 1
}

command -v openssl >/dev/null || fail "openssl is required"

# 32-byte, NUL-padded footer field.
field() {
	printf '%s' "$1"
	dd if=/dev/zero bs=1 count=$((32 - ${#1})) 2>/dev/null
}

# A body larger than one 1 MiB chunk, so the two-level hash is exercised.
head -c 1200000 /dev/urandom >"$work/body"
{
	dd if=/dev/zero bs=1 count=96 2>/dev/null
	field "C_STRUCT_UNSTABLE"
	field "test-1"
	field "v2.0.1"
	field "linux_amd64"
	field "4"
	dd if=/dev/zero bs=1 count=256 2>/dev/null
} >"$work/footer"
cat "$work/body" "$work/footer" >"$work/qdrant.duckdb_extension"

[ "$(wc -c <"$work/qdrant.duckdb_extension" | tr -d ' ')" -ge 512 ] || fail "test fixture is too small"

openssl genrsa -out "$work/test.private.pem" 2048 2>/dev/null
openssl rsa -in "$work/test.private.pem" -pubout -out "$work/test.pub.pem" 2>/dev/null

# 1. Sign and verify.
"$root/scripts/sign-extension.sh" sign "$work/qdrant.duckdb_extension" "$work/test.private.pem" >/dev/null
"$root/scripts/sign-extension.sh" verify "$work/qdrant.duckdb_extension" "$work/test.pub.pem" >/dev/null
pass "a signed extension verifies with its public key"

# 2. One changed byte must fail.
cp "$work/qdrant.duckdb_extension" "$work/flipped.duckdb_extension"
size=$(wc -c <"$work/flipped.duckdb_extension" | tr -d ' ')
printf '\377' | dd of="$work/flipped.duckdb_extension" bs=1 seek=$((size / 2)) conv=notrunc 2>/dev/null
if "$root/scripts/sign-extension.sh" verify "$work/flipped.duckdb_extension" "$work/test.pub.pem" >/dev/null 2>&1; then
	fail "a one-byte flip still verified"
fi
pass "a one-byte flip does not verify"

# 3. The two-level hash is not sha256sum of the file.
two_level=$("$root/scripts/sign-extension.sh" hash "$work/qdrant.duckdb_extension")
whole_file=$(openssl dgst -sha256 -binary <"$work/qdrant.duckdb_extension" | od -An -v -tx1 | tr -d ' \n')
[ "$two_level" != "$whole_file" ] || fail "the two-level hash equals sha256 of the file"
pass "the signing hash differs from sha256sum"

# 4. The tree builder reads the footer and publishes both paths.
REPOSITORY_URL="https://extensions.example.test/qdrant" \
	"$root/scripts/build-extension-repo.sh" "$work/qdrant.duckdb_extension" "$work/repo" \
	"$work/test.pub.pem" "$root/keys/qdrant-reserve.pub.pem" >/dev/null 2>&1
[ -f "$work/repo/v2.0.1/linux_amd64/qdrant.duckdb_extension.gz" ] ||
	fail "missing the latest path"
[ -f "$work/repo/qdrant/test-1/v2.0.1/linux_amd64/qdrant.duckdb_extension.gz" ] ||
	fail "missing the versioned path"
[ "$(grep -c 'BEGIN PUBLIC KEY' "$work/repo/.well-known/duckdb-extension-repo.json")" = 2 ] ||
	fail "the repository key file does not list both keys"
grep -q '"version": 1' "$work/repo/.well-known/duckdb-extension-repo.json" ||
	fail "the metadata file has no version field"
grep -q '"repository_url": "https://extensions.example.test/qdrant"' \
	"$work/repo/.well-known/duckdb-extension-repo.json" ||
	fail "the metadata file has no repository_url field"
pass "the repository tree has the latest path, the versioned path, both keys and metadata"

# 4b. The builder refuses a signature from a key the repository does not publish.
openssl genrsa -out "$work/other.private.pem" 2048 2>/dev/null
cp "$work/qdrant.duckdb_extension" "$work/other.duckdb_extension"
"$root/scripts/sign-extension.sh" sign "$work/other.duckdb_extension" "$work/other.private.pem" >/dev/null
if "$root/scripts/build-extension-repo.sh" "$work/other.duckdb_extension" "$work/repo-other" \
	"$root/keys/qdrant-release.pub.pem" "$root/keys/qdrant-reserve.pub.pem" >/dev/null 2>&1; then
	fail "the builder accepted a signature from an unknown key"
fi
pass "the builder refuses a signature from an unknown key"

# 4c. Unsafe repository URLs, version segments, and footer fields are refused.
for bad_url in "http://extensions.example.test/qdrant" "https://extensions.example.test/qdrant/" 'https://extensions.example.test/"qdrant'; do
	if REPOSITORY_URL="$bad_url" \
		"$root/scripts/build-extension-repo.sh" "$work/qdrant.duckdb_extension" "$work/repo-bad-url" \
		"$work/test.pub.pem" >/dev/null 2>&1; then
		fail "the builder accepted unsafe REPOSITORY_URL: $bad_url"
	fi
done
if EXTENSION_VERSION="../../escape" \
	"$root/scripts/build-extension-repo.sh" "$work/qdrant.duckdb_extension" "$work/repo-bad-version" \
	"$work/test.pub.pem" >/dev/null 2>&1; then
	fail "the builder accepted a traversal EXTENSION_VERSION"
fi
if EXTENSION_VERSION="bad version" \
	"$root/scripts/build-extension-repo.sh" "$work/qdrant.duckdb_extension" "$work/repo-bad-space" \
	"$work/test.pub.pem" >/dev/null 2>&1; then
	fail "the builder accepted a space in EXTENSION_VERSION"
fi
pass "the builder refuses unsafe repository URLs and path segments"

# 5. The builder refuses an unsigned build.
cat "$work/body" >"$work/unsigned.duckdb_extension"
{
	dd if=/dev/zero bs=1 count=96 2>/dev/null
	field "C_STRUCT_UNSTABLE"
	field "test-1"
	field "v2.0.1"
	field "linux_amd64"
	field "4"
	dd if=/dev/zero bs=1 count=256 2>/dev/null
} >>"$work/unsigned.duckdb_extension"
if "$root/scripts/build-extension-repo.sh" "$work/unsigned.duckdb_extension" "$work/repo3" \
	"$root/keys/qdrant-release.pub.pem" >/dev/null 2>&1; then
	fail "the builder accepted an unsigned build"
fi
pass "the builder refuses an unsigned build"

printf 'all signing checks passed\n'

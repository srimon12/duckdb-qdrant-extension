#!/usr/bin/env bash
#
# End-to-end check of the signed custom extension repository with a real
# DuckDB 2.0.1 CLI. Signs an extension with an ephemeral RSA-2048 key, builds
# the static tree, then verifies rejection and acceptance against local paths:
#
#   1. LOAD of the local signed file without -unsigned fails.
#   2. Pinning the wrong public key fails INSTALL.
#   3. Keyless CREATE EXTENSION REPOSITORY pins .well-known and installs.
#   4. INSTALL AND LOAD succeeds, is reported as a repository install, and the
#      pinned fingerprint matches the signing key.
#   5. A later session LOADs by repository name without the opt-in.
#   6. A tampered .gz file fails the signature check.
#
# No network, Docker, or Qdrant server is needed. The ephemeral private key is
# created and deleted under a temporary directory.
#
# Usage:
#   DUCKDB_CLI=/path/to/duckdb scripts/test-repository-e2e.sh <extension-file>
#   DUCKDB_CLI=/path/to/duckdb scripts/test-repository-e2e.sh <artifact-dir>

set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
duckdb_cli=${DUCKDB_CLI:-duckdb}
target=${1:?usage: test-repository-e2e.sh <extension-file-or-artifact-dir>}

if [ -d "$target" ]; then
	extension=$(find "$target" -name 'qdrant.duckdb_extension' -type f | sort | head -n 1)
else
	extension=$target
fi
[ -n "${extension:-}" ] && [ -f "$extension" ] || {
	echo "error: no qdrant.duckdb_extension found in $target" >&2
	exit 1
}
command -v "$duckdb_cli" >/dev/null 2>&1 || [ -x "$duckdb_cli" ] || {
	echo "error: DuckDB CLI not found: $duckdb_cli" >&2
	exit 1
}
for command in openssl gzip dd; do
	command -v "$command" >/dev/null 2>&1 || {
		echo "error: missing required command: $command" >&2
		exit 1
	}
done

work=$(mktemp -d "${TMPDIR:-/tmp}/duckdb-qdrant-e2e.XXXXXX")
trap 'rm -rf "$work"' EXIT

# Keep repository registrations and installed extensions inside the temp work
# directory so repeated runs do not touch the user's ~/.duckdb state.
mkdir -p "$work/home"
if command -v cygpath >/dev/null 2>&1; then
	home_prefix=$(cygpath -m "$work/home")
else
	home_prefix=$(cd "$work/home" && pwd)
fi
bad_ca="$work/bad-ca.pem"
printf 'not a certificate\n' >"$bad_ca"
if command -v cygpath >/dev/null 2>&1; then
	bad_ca_sql=$(cygpath -m "$bad_ca")
else
	bad_ca_sql=$bad_ca
fi

pass() {
	printf 'ok: %s\n' "$1"
}
fail() {
	printf 'FAIL: %s\n' "$1" >&2
	exit 1
}

mkdir -p "$work/signed"
signed="$work/signed/qdrant.duckdb_extension"
cp "$extension" "$signed"

openssl genrsa -out "$work/test.private.pem" 2048 2>/dev/null
openssl rsa -in "$work/test.private.pem" -pubout -out "$work/test.pub.pem" 2>/dev/null
bash "$root/scripts/sign-extension.sh" sign "$signed" "$work/test.private.pem" >/dev/null
bash "$root/scripts/sign-extension.sh" verify "$signed" "$work/test.pub.pem" >/dev/null
fingerprint=$(bash "$root/scripts/sign-extension.sh" fingerprint "$work/test.pub.pem")
fingerprint=${fingerprint#sha256:}

repo="$work/repo"
REPOSITORY_URL="https://extensions.example.test/qdrant" \
	bash "$root/scripts/build-extension-repo.sh" "$signed" "$repo" "$work/test.pub.pem" >/dev/null 2>&1

if command -v cygpath >/dev/null 2>&1; then
	prefix=$(cygpath -m "$repo")
else
	prefix=$(cd "$repo" && pwd)
fi

run_sql() {
	HOME="$home_prefix" USERPROFILE="$home_prefix" XDG_CONFIG_HOME="$home_prefix/.config" \
		"$duckdb_cli" -no-init -no-agent -list "$@"
}

# 1. A local file signed with a custom key is checked against the core keys.
if run_sql -cmd "LOAD '$signed';" >/dev/null 2>&1; then
	fail "a local signed extension loaded without -unsigned"
fi
pass "a local signed extension is rejected without -unsigned"

# 2. A repository pinned to a different key rejects the signature.
release_key=$(cat "$root/keys/qdrant-release.pub.pem")
bad_repo="qdrant_e2e_bad_$$"
if out=$(run_sql -cmd "
SET allow_extension_repositories = 'allowed';
CREATE EXTENSION REPOSITORY $bad_repo WITH PREFIX '$prefix' USING PUBLIC KEY '$release_key';
INSTALL AND LOAD qdrant FROM $bad_repo;
" 2>&1); then
	fail "INSTALL accepted a signature from the wrong pinned key"
fi
printf '%s' "$out" | grep -qi 'signature' ||
	fail "wrong-key failure did not mention the signature: $out"
pass "the wrong pinned key rejects the extension"

# 3-4. Keyless registration reads .well-known and installs the signed build.
repo_name="qdrant_e2e_$$"
out=$(run_sql -cmd "
SET allow_extension_repositories = 'allowed';
CREATE EXTENSION REPOSITORY $repo_name WITH PREFIX '$prefix';
INSTALL AND LOAD qdrant FROM $repo_name;
SELECT loaded || ':' || install_mode || ':' || installed_from
FROM duckdb_extensions()
WHERE extension_name = 'qdrant' AND installed_from = '$repo_name';
SELECT count(*) FROM duckdb_functions()
WHERE function_name IN (
  'qdrant_query','qdrant_hybrid','qdrant_hybrid_text','qdrant_text','qdrant_batch',
  'qdrant_recommend','qdrant_discover','qdrant_context','qdrant_scroll',
  'qdrant_collections','qdrant_collection_info','qdrant_scan','qdrant_raw_query',
  'qdrant_upsert','qdrant_upsert_one'
);
" 2>&1)
printf '%s\n' "$out" | grep -q "true:REPOSITORY:$repo_name" ||
	fail "INSTALL AND LOAD did not report a repository install: $out"
printf '%s\n' "$out" | grep -qx '15' ||
	fail "the loaded extension did not register its fifteen functions: $out"
printf '%s\n' "$out" | grep -q "$fingerprint" ||
	fail "CREATE did not report the signing key fingerprint: $out"
pass "keyless repository registration, INSTALL AND LOAD, and fingerprint match"

# 5. A later session loads by repository name without the opt-in.
out=$(run_sql -cmd "
LOAD qdrant FROM $repo_name;
SELECT count(*) FROM duckdb_functions() WHERE function_name LIKE 'qdrant_%';
" 2>&1)
printf '%s\n' "$out" | tail -n 1 | grep -qx '15' ||
	fail "a later session could not LOAD from the repository: $out"
pass "a later session loads by repository name without the opt-in"

# 5b. Settings validation, redaction, write gating, and bind-time checks work
# without a running Qdrant server.
out=$(run_sql -cmd "
LOAD qdrant FROM $repo_name;
SELECT current_setting('qdrant_max_points') || ':' || current_setting('qdrant_deadline_ms') || ':' || current_setting('qdrant_max_request_bytes') || ':' || current_setting('qdrant_max_response_bytes') || ':' || current_setting('qdrant_max_concurrent_calls');
" 2>&1)
printf '%s\n' "$out" | grep -qx '100000:300000:8388608:67108864:8' ||
	fail "unexpected default budgets: $out"
pass "budget settings have the documented defaults"

out=$(run_sql -cmd "
LOAD qdrant FROM $repo_name;
SET qdrant_api_key = 'test-secret-value';
SELECT current_setting('qdrant_api_key');
SET qdrant_api_key = current_setting('qdrant_api_key');
SELECT current_setting('qdrant_api_key');
" 2>&1)
if printf '%s' "$out" | grep -q 'test-secret-value'; then
	fail "current_setting leaked the raw API key: $out"
fi
[ "$(printf '%s\n' "$out" | grep -c 'qdrant-key-redacted:')" -ge 2 ] ||
	fail "the API key was not redacted or the token was not reused: $out"
pass "qdrant_api_key is redacted and a token round-trip is stable"

for bad_sql in \
	"SET qdrant_allow_hosts = 'host:notaport';" \
	"SET qdrant_allow_hosts = ',';" \
	"SET qdrant_max_points = -1;" \
	"SET qdrant_deadline_ms = -1;" \
	"SET qdrant_max_request_bytes = -1;" \
	"SET qdrant_max_response_bytes = -1;" \
	"SET qdrant_max_concurrent_calls = -1;" \
	"SET qdrant_timeout_secs = 0;" \
	"SET qdrant_proxy = 'http://user:pass@127.0.0.1:8080';" \
	"SET qdrant_url = 'http://user:pass@127.0.0.1:6334';"
do
	if out=$(run_sql -cmd "LOAD qdrant FROM $repo_name; $bad_sql" 2>&1); then
		fail "invalid setting was accepted: $bad_sql"
	fi
done
pass "invalid safety settings are rejected"

if out=$(run_sql -cmd "
LOAD qdrant FROM $repo_name;
SELECT * FROM qdrant_upsert(collection := 'x', ids := ['1'], vectors := [[1.0, 2.0]]::DOUBLE[][]);
" 2>&1); then
	fail "qdrant_upsert succeeded while writes are disabled"
fi
printf '%s' "$out" | grep -q 'writes are disabled' ||
	fail "write gate error was not clear: $out"
if out=$(run_sql -cmd "
LOAD qdrant FROM $repo_name;
SET qdrant_allow_writes = true;
SET qdrant_max_points = 1;
SELECT * FROM qdrant_upsert(collection := 'x', ids := ['1', '2'], vectors := [[1.0, 2.0], [3.0, 4.0]]::DOUBLE[][]);
" 2>&1); then
	fail "qdrant_upsert batch above qdrant_max_points succeeded"
fi
printf '%s' "$out" | grep -q 'qdrant_max_points' ||
	fail "upsert budget error was not clear: $out"
pass "writes are refused by default and upsert respects qdrant_max_points"

if out=$(run_sql -cmd "
LOAD qdrant FROM $repo_name;
SET qdrant_url = 'https://127.0.0.1:6334';
SET qdrant_ca_cert_path = '$bad_ca_sql';
SELECT * FROM qdrant_collections();
" 2>&1); then
	fail "invalid qdrant_ca_cert_path was accepted"
fi
printf '%s' "$out" | grep -q 'PEM CERTIFICATE' ||
	fail "CA validation error was not clear: $out"
if out=$(run_sql -cmd "
LOAD qdrant FROM $repo_name;
SET qdrant_url = 'http://127.0.0.1:29999';
SET qdrant_deadline_ms = 1;
SELECT * FROM qdrant_collections();
" 2>&1); then
	fail "qdrant_deadline_ms was not enforced on an unreachable endpoint"
fi
printf '%s' "$out" | grep -q 'qdrant_deadline_ms' ||
	fail "deadline error was not clear: $out"
pass "invalid CA bundles and expired deadlines fail cleanly"

if out=$(run_sql -cmd "
LOAD qdrant FROM $repo_name;
SELECT * FROM qdrant_raw_query(collection := 'x', request := '{\"query\":[1.0],\"unknown\":1}');
" 2>&1); then
	fail "qdrant_raw_query accepted an unknown request field"
fi
printf '%s' "$out" | grep -q 'unsupported raw request field' ||
	fail "raw request whitelist error was not clear: $out"
if out=$(run_sql -cmd "
LOAD qdrant FROM $repo_name;
SELECT * FROM qdrant_scan(collection := 'x', fields := 'year BIGINT, YEAR DOUBLE');
" 2>&1); then
	fail "qdrant_scan accepted duplicate field names"
fi
printf '%s' "$out" | grep -qi 'appears more than once' ||
	fail "duplicate field error was not clear: $out"
if out=$(run_sql -cmd "
LOAD qdrant FROM $repo_name;
SET qdrant_max_points = 2;
SELECT * FROM qdrant_query(collection := 'x', query := [1.0, 2.0]::DOUBLE[], \"limit\" := 3);
" 2>&1); then
	fail "qdrant_max_points did not reject an oversized query"
fi
printf '%s' "$out" | grep -q 'qdrant_max_points' ||
	fail "budget error was not clear: $out"
pass "raw request whitelist, typed field validation, and point budget fail at bind time"

# 6. Tampering the published bytes fails the signature check.
tampered="$work/repo-tampered"
cp -R "$repo" "$tampered"
gz=$(find "$tampered" -mindepth 3 -maxdepth 3 -name 'qdrant.duckdb_extension.gz' -type f | head -n 1)
[ -n "$gz" ] && [ -f "$gz" ] || fail "no latest-path .gz in the repository tree"
gzip -dc "$gz" >"$work/tampered.extension"
size=$(wc -c <"$work/tampered.extension" | tr -d ' ')
printf '\377' | dd of="$work/tampered.extension" bs=1 seek=$((size / 2)) conv=notrunc 2>/dev/null
gzip -9 -n -c "$work/tampered.extension" >"$gz"
if command -v cygpath >/dev/null 2>&1; then
	tampered_prefix=$(cygpath -m "$tampered")
else
	tampered_prefix=$(cd "$tampered" && pwd)
fi
tampered_repo="qdrant_e2e_tampered_$$"
if out=$(run_sql -cmd "
SET allow_extension_repositories = 'allowed';
CREATE EXTENSION REPOSITORY $tampered_repo WITH PREFIX '$tampered_prefix';
INSTALL AND LOAD qdrant FROM $tampered_repo;
" 2>&1); then
	fail "INSTALL accepted a tampered extension"
fi
printf '%s' "$out" | grep -qi 'signature' ||
	fail "tampered extension failure did not mention the signature: $out"
pass "a tampered extension is rejected"

printf 'all repository end-to-end checks passed\n'

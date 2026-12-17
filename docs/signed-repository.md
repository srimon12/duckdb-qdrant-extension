# Shipping the extension through a signed repository

`qdrant` is a third-party extension. Before DuckDB 2.0 the only way to load it
was `-unsigned`, which turns off signature checks for **every** extension in
that session. DuckDB 2.0 adds a third trust set, user-provided keys, and this
repository uses it. A signed repository extension installs and loads without
`-unsigned`, and every other extension keeps its own signature check.

This document describes the format, the scripts, the tree to upload, the
publishing workflow, and the parts of the behaviour that bite. The format is
not ours: it mirrors DuckDB v2.0.1. Where a claim matters, the source file is
named.

## The binary footer

Every build appends a 512-byte footer. The last 256 bytes are the RSA signature;
the 256 bytes before it are eight 32-byte metadata fields:

| Offset from end of file | Size | Content |
| --- | --- | --- |
| -512 | 96 bytes | Three unused fields |
| -416 | 32 bytes | ABI type: `CPP`, `C_STRUCT` or `C_STRUCT_UNSTABLE` |
| -384 | 32 bytes | Extension version |
| -352 | 32 bytes | DuckDB version (the C API version for `C_STRUCT`) |
| -320 | 32 bytes | Platform |
| -288 | 32 bytes | Magic value `4` |
| -256 | 256 bytes | RSA signature |

Read the footer of a build with:

```bash
tail -c 512 qdrant.duckdb_extension | head -c 256 | tr -s '\0' '\n' | grep .
```

The fields are fixed-width and NUL padded; the version field for a release
build is the release tag (or the short commit hash for a local build). The
fields look like this:

```text
C_STRUCT_UNSTABLE
<extension-version>
v2.0.1
linux_amd64
4
```

The `Makefile` sets `USE_UNSTABLE_C_API=1`, so the ABI is
`C_STRUCT_UNSTABLE`. That build loads only in the exact DuckDB version in the
footer. **Every DuckDB release needs a rebuild and a re-signature.** The
versioned path in the repository therefore has one object per platform per
DuckDB version.

## The hash

DuckDB does not sign `sha256(file)`. It splits everything before the signature
into 1 MiB chunks, hashes each chunk with SHA-256, concatenates the 32-byte
digests, and hashes that. `scripts/sign-extension.sh` does exactly this. The
reference is `duckdb/duckdb` v2.0.1 `scripts/compute-extension-hash.sh` and
`src/main/extension/extension_load.cpp` (`InitializeAncillaryData`,
`ComputeFinalHash`).

`sha256sum` of the same file is a different value; `scripts/test-signing.sh`
asserts that the two differ. Signing that hash with an RSA-2048 key, using
`openssl pkeyutl -sign -pkeyopt digest:sha256`, produces the 256-byte block in
the footer. The key must be exactly 2048 bits because the slot is 256 bytes;
DuckDB rejects anything else with `extensions are signed using 2048 bit RSA
keys`.

Do not run `strip` on a `.duckdb_extension`. The footer is the last 512 bytes
of the file, and `strip` rewrites the binary. The `strip = true` in
`Cargo.toml` is a different thing: it strips the compiled library before the
build appends the footer.

## Sign and verify

The private key stays outside the repository. Generate one with OpenSSL:

```bash
openssl genrsa -out signing_key.pem 2048
openssl rsa -in signing_key.pem -pubout -out signing_key.pub
openssl pkey -pubin -in signing_key.pub -outform DER | openssl dgst -sha256
```

The last command prints the fingerprint, the SHA-256 of the DER encoding of the
public key. `CREATE EXTENSION REPOSITORY` prints the same value as
`sha256:<hex>`. That is the value a client compares after pinning the key.

Sign a build and verify the result:

```bash
scripts/sign-extension.sh sign build/release/qdrant.duckdb_extension signing_key.pem
scripts/sign-extension.sh verify build/release/qdrant.duckdb_extension keys/qdrant-release.pub.pem
```

`sign` writes in place by default and refuses to return a signature that the
public half of the key does not verify. `verify` recomputes the hash and fails
on one changed byte. Neither command needs a DuckDB install, and neither
touches the network.

With `make`:

```bash
make sign SIGNING_KEY=/path/to/signing_key.pem
make repo
```

`make repo` defaults `REPOSITORY_URL` to
`https://srimon12.github.io/duckdb-qdrant-extension` and writes to
`out/repository`.

The keys currently published are:

| Key | File | Fingerprint |
| --- | --- | --- |
| release | `keys/qdrant-release.pub.pem` | `sha256:895450d57a8701ba79c91117ed9193a5f9b427fc83c2d57293199df8d37da594` |
| reserve | `keys/qdrant-reserve.pub.pem` | `sha256:672f5a4cae38524a01904c863172a544b07a2dba8ca5911f3acec8e8f381a0b5` |

Only the public halves are in git. The private keys must never be committed.
`EXTENSION_SIGNING_KEY` is the GitHub Actions secret that holds the release
private key. The reserve private key is kept offline for rotation.

## The repository tree

The tree is a static layout. DuckDB constructs each URL from the prefix, its own
version, the platform and the extension name
(`src/main/extension/extension_install.cpp`, `ExtensionUrlTemplate`):

```text
<prefix>/.well-known/duckdb-extension-repo.json
<prefix>/<duckdb_version>/<platform>/<name>.duckdb_extension.gz
<prefix>/<name>/<extension_version>/<duckdb_version>/<platform>/<name>.duckdb_extension.gz
```

The third path is requested only by
`INSTALL qdrant FROM veristamp VERSION '<extension_version>'`. Publish it for
pinned releases; publish the first for `INSTALL` without `VERSION`.

The prefix must not end in a slash. DuckDB concatenates it with a path that
already starts with `/` (`ExtensionUrlTemplate`).

Build the tree from a signed binary:

```bash
REPOSITORY_URL=https://srimon12.github.io/duckdb-qdrant-extension \
  scripts/build-extension-repo.sh \
  build/release/qdrant.duckdb_extension \
  out/repository \
  keys/qdrant-release.pub.pem \
  keys/qdrant-reserve.pub.pem
```

The builder reads the name, DuckDB version, platform and ABI from the footer.
It refuses a binary whose last 256 bytes are all zero, because that build was
never signed. It also verifies the signature against one of the public keys
passed on the command line and refuses a build signed with any other key. That
includes a release signed with a secret that does not match the published
keys. `EXTENSION_VERSION=<tag>` overrides the extension version used in the
versioned path; without it the version recorded in the footer is used.

Output for one platform:

```text
.well-known/duckdb-extension-repo.json
qdrant/<extension_version>/<duckdb_version>/<platform>/qdrant.duckdb_extension.gz
<duckdb_version>/<platform>/qdrant.duckdb_extension.gz
```

Run the builder once per platform into the same `out/repository`, then upload
that directory unchanged.

### The metadata file

`.well-known/duckdb-extension-repo.json` follows the DuckDB 2.0.1 format:

```json
{
  "version": 1,
  "repository_url": "https://srimon12.github.io/duckdb-qdrant-extension",
  "signature_keys": [
    "-----BEGIN PUBLIC KEY-----\n...\n-----END PUBLIC KEY-----\n",
    "-----BEGIN PUBLIC KEY-----\n...\n-----END PUBLIC KEY-----\n"
  ]
}
```

`version` is `1`. `repository_url` is the HTTPS prefix without a trailing
slash. It is needed for registration by host name; a prefix registration reads
only `signature_keys`. The builder omits `repository_url` when
`REPOSITORY_URL` is unset, but rejects an `http://` URL or a trailing slash.
Both public keys are listed so a client that fetches the file pins both and
rotation needs no re-upload.

The metadata file is at most 64 KiB. A key is PEM or the base64 body of the
PEM.

### Object headers

Do not set `Content-Encoding` on the `.gz` objects. DuckDB detects gzip from the
file bytes (`GZipFileSystem::CheckIsZip`), and DuckDB's own upload script does
not set the header either. A wrongly set `Content-Encoding: gzip` makes other
clients decompress the object before DuckDB sees it, and the signature check
then fails on the wrong bytes. `Content-Type: application/gzip` is fine.

## Hosting

The release workflow is configured to serve the tree from GitHub Pages at:

```text
https://srimon12.github.io/duckdb-qdrant-extension
```

That is a project path on a shared host, so clients register it **by prefix**
with `SET allow_extension_repositories = 'allowed'`. They cannot use the
host-only form `CREATE EXTENSION REPOSITORY srimon12.github.io`, which reads
`.well-known/duckdb-extension-repo.json` at the domain root. If you move the
tree to a custom domain whose root you control, set the repository variable
`EXTENSION_REPO_URL` to that HTTPS prefix; the metadata file already carries
`repository_url`, and the host form works on the custom domain.

GitHub Pages is a static file host. It must be enabled once in repository
Settings -> Pages -> Source: **GitHub Actions**. Pages ignores paths starting
with a dot unless a `.nojekyll` file is at the site root, so the publish job
creates `repo/.nojekyll` before uploading. The publish job also writes
`SHA256SUMS` from the final tree. Pages does not need a bucket, an AWS key, or
another secret.

Any static HTTPS host works the same way. If you use an S3-compatible bucket
behind a custom domain, copy the tree as-is, leave `Content-Encoding` unset,
and register the public HTTPS prefix by prefix. An `s3://` prefix is supported
by DuckDB but requires `httpfs` and a client secret; it is not wired here.

A local directory also works as a prefix. `scripts/test-repository-e2e.sh`
uses this to exercise real DuckDB 2.0.1 install and load without a network.

For local testing, create a directory per platform and publish the tree as-is;
`out/repository` is the directory to serve.

## Releasing

`.github/workflows/MainDistributionPipeline.yml` builds the platforms on every
PR and on `main` using the pinned `extension-ci-tools` commit. A tag push that
starts with `v` also runs the `publish` job:

1. It checks that secret `EXTENSION_SIGNING_KEY` is set.
2. It signs every downloaded `qdrant.duckdb_extension` with that key.
3. It builds the repository tree with `scripts/build-extension-repo.sh`, which
   refuses any signature that does not verify against `keys/qdrant-release.pub.pem`
   or `keys/qdrant-reserve.pub.pem`.
4. It creates `.nojekyll` and `SHA256SUMS`.
5. It uploads the tree as a GitHub Pages artifact and deploys it.

The only required repository secret is `EXTENSION_SIGNING_KEY`. Its private
key must correspond to one of the two published public keys. The repository
variable `EXTENSION_REPO_URL` is optional and only overrides the default Pages
prefix for a custom domain.

Manual release steps, after this branch is merged:

1. In repository Settings -> Pages, set Source to **GitHub Actions** (once).
2. Confirm `EXTENSION_SIGNING_KEY` is set to the private half of
   `keys/qdrant-release.pub.pem` or `keys/qdrant-reserve.pub.pem`. The builder
   in the publish job fails loudly if it is not.
3. Push a version tag, for example `git tag v0.1.0 && git push origin v0.1.0`.
   That tag also becomes the extension version in the versioned path.
4. Wait for `Main Extension Distribution Pipeline` to finish. Then check:

   ```bash
   curl -I https://srimon12.github.io/duckdb-qdrant-extension/v2.0.1/linux_amd64/qdrant.duckdb_extension.gz
   curl -I https://srimon12.github.io/duckdb-qdrant-extension/.well-known/duckdb-extension-repo.json
   curl -fsS https://srimon12.github.io/duckdb-qdrant-extension/SHA256SUMS
   ```

5. Run the install SQL in the [main README](../README.md#install) with the DuckDB
   2.0.1 CLI, and check `duckdb_extensions()`.

No merge, tag, release, Pages publish, or key upload is performed by this
branch. Those steps wait for an explicit release signal.

### CI stages

The publish job uses the raw OpenSSL path in `scripts/sign-extension.sh`, not
DuckDB's `scripts/extension-upload-single.sh`, for three reasons:

- Without `DUCKDB_DEPLOY_SCRIPT_MODE=for_real`, that script uploads nothing and
  still exits 0.
- It fails silently on the bash 3.2 that ships with macOS
  (`extra_upload_args[@]: unbound variable`).
- It assumes rclone and DuckDB's own layout; this repository already has a
  signer and a tree builder that run anywhere OpenSSL exists.

The `Signed repository end-to-end` job downloads the built `linux_amd64`
artifact, installs the DuckDB 2.0.1 CLI, and runs
`scripts/test-repository-e2e.sh`. The test uses an ephemeral RSA-2048 key (not
a repository secret) and a local directory prefix to prove rejection of a
wrong pinned key and a tampered `.gz`, keyless `.well-known` registration,
signed `INSTALL AND LOAD`, fingerprint reporting, and a later-session `LOAD`.

## Which keys are checked

A valid signature is not enough: it has to come from the key set that matches
where the extension came from (`extension_helper.cpp`,
`GetTrustedPublicKeys`):

- Core keys: embedded in DuckDB. Also the fallback for any origin DuckDB does
  not recognize.
- Community keys: trusted only while `allow_community_extensions` is on.
- User-provided keys: the keys pinned for one repository, trusted only for
  extensions from that repository.

The consequence, verified against v2.0.1, is that **the pinned key only counts
when the extension is installed and loaded by repository name**. A bare `LOAD`
trusts only the core and community keys (`extension_load.cpp`,
`ResolveTrustedSignatureOrigin`). The same applies to a local file, an explicit
URL, and autoloading.

`scripts/build-extension-repo.sh` publishes both the release and the reserve
public key in `.well-known/duckdb-extension-repo.json`, so a client that pins
the file pins both at once.

DuckDB 2.0.1 uses `allow_extension_repositories` with four values: `hosts`
(default), `allowed`, `hosts_only`, and `forbidden`. Adding a repository by
prefix requires `allowed`; existing repositories stay trusted for `LOAD` under
the default. During one process the value can only tighten, never loosen.

## Rotation

There is no revocation and no expiry. The only way to rotate is to re-pin on
each client and re-sign the published files. Order matters:

1. Pin old and new keys on each client:
   `CREATE OR REPLACE EXTENSION REPOSITORY veristamp WITH PREFIX 'https://srimon12.github.io/duckdb-qdrant-extension' USING PUBLIC KEYS '<old>', '<new>';`
2. Re-sign and re-upload the extension with the new key and run
   `FORCE INSTALL qdrant FROM veristamp;` on clients.
3. Only now remove the old key with another `CREATE OR REPLACE`.

Removing the old key before step 2 makes the next `LOAD` fail, because the
installed binary is still signed with the old key.

## Failure table

Trimmed to the rows that apply to this repository on DuckDB 2.0.1.

| Statement | Keys checked | Result |
| --- | --- | --- |
| `INSTALL qdrant FROM veristamp`, then `LOAD qdrant FROM veristamp` | pinned | works |
| `INSTALL AND LOAD qdrant FROM veristamp` | pinned | works |
| `INSTALL AND LOAD qdrant FROM 'veristamp'` after registration | pinned | works |
| `LOAD qdrant FROM veristamp` in a later session | pinned | works |
| `INSTALL qdrant FROM 'https://<host>'` | core | invalid signature |
| `SET custom_extension_repository`, then `INSTALL qdrant` | core | invalid signature |
| `INSTALL 'https://<host>/.../qdrant.duckdb_extension.gz'` | core | invalid signature |
| `LOAD './qdrant.duckdb_extension'` | core | invalid signature unless `-unsigned` |
| `LOAD qdrant` | core or community | not found |
| `UPDATE EXTENSIONS` with a loaded extension on Windows | pinned | fails to replace the locked DLL; restart, then `FORCE INSTALL` |

## What this repository tests

- `scripts/test-signing.sh` (run in CI): synthetic 1.2 MiB extension, RSA-2048
  sign/verify, one-byte flip rejection, two-level hash differs from
  `sha256sum`, tree metadata with `version` and `repository_url`, latest and
  versioned paths, unsigned-build rejection, unknown-key rejection, and
  rejection of unsafe repository URLs, traversal versions, and bad footer
  segments.
- `scripts/test-repository-e2e.sh` (run locally and in CI): real DuckDB 2.0.1
  CLI against a local directory repository built from an ephemeral key, using
  a temporary home directory; local signed-file rejection, wrong pinned-key
  rejection, keyless registration, `INSTALL AND LOAD`, `duckdb_extensions()`
  fingerprint, later-session `LOAD`, tampered-byte rejection, documented
  budget defaults, and bind-time SQL checks for settings validation, API-key
  redaction and token reuse, default write denial, upsert budget, raw-request
  whitelist errors, typed field validation, invalid CA bundles, deadline
  errors, and the point budget.
- `cargo test --workspace` and the live test against `qdrant/qdrant:v1.20.4`
  (see the CI workflow).

## What this repository does not test

- A live `INSTALL` from the GitHub Pages URL. The branch does not publish
  Pages or push a tag; the URL works after the manual release steps above.
- Live TLS validation with `qdrant_ca_cert_path` or TLS through `qdrant_proxy`
  against a TLS-enabled Qdrant. CA PEM/DER parsing, endpoint validation, and
  HTTP CONNECT forwarding are covered by unit/config and local proxy checks only.
- Host-based registration (`CREATE EXTENSION REPOSITORY <domain>`). A project
  Pages site is not a domain root; use a custom domain root to test it.
- `s3://` repository prefixes and private buckets. The default is a public
  HTTPS prefix.
- The `C_STRUCT` stable-ABI copy-forward. This build is `C_STRUCT_UNSTABLE`.

## References

- DuckDB docs, [Extension Repositories](https://duckdb.org/docs/2.0/extensions/extension_repositories)
- DuckDB docs, [Publishing an Extension Repository](https://duckdb.org/docs/2.0/extensions/publishing_extension_repositories)
- DuckDB docs, [Securing Extensions](https://duckdb.org/docs/2.0/operations_manual/securing_duckdb/securing_extensions)
- `duckdb/duckdb` v2.0.1: `scripts/compute-extension-hash.sh`,
  `scripts/extension-upload-single.sh`,
  `src/main/extension/extension_load.cpp`,
  `src/main/extension/extension_install.cpp`,
  `src/main/extension/extension_install_dynamic.cpp`,
  `src/main/extension/extension_helper.cpp`

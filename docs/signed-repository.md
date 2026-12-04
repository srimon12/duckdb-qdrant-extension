# Shipping the extension through a signed repository

`qdrant` is a third-party extension. Before DuckDB 2.0 the only way to load it
was `-unsigned`, which turns off signature checks for **every** extension in
that session. DuckDB 2.0 adds a third trust set, user-provided keys, and this
repository uses it. The published extension installs and loads without
`-unsigned`, and every other extension keeps its own signature check.

This document describes the format, the scripts, the tree to upload and the
parts of the behaviour that bite. The format is not ours: it is a mirror of
DuckDB v2.0.0. Where a claim matters, the source file is named.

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

For the current release build this prints:

```text
C_STRUCT_UNSTABLE
ae173be
v2.0.0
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
reference is `duckdb/duckdb` v2.0.0 `scripts/compute-extension-hash.sh` and
`src/main/extension/extension_load.cpp` (`InitializeAncillaryData`,
`ComputeFinalHash`).

`sha256sum` of the same file is a different value. For the test build:

```text
sha256sum (wrong):         deefbe5fbc8ee248c8d7d9af9364082bb39054ac31dd4de0a2b4cec2c3676ad8
DuckDB two-level hash:     404754a540709df9e125cdcdafa630c0bb632500d365e8134c938a0a8a083c99
```

Signing that hash with an RSA-2048 key, using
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

## The repository tree

The tree is a static layout. DuckDB constructs each URL from the prefix, its own
version, the platform and the extension name
(`src/main/extension/extension_install.cpp`, `ExtensionUrlTemplate`):

```text
<prefix>/.well-known/duckdb-extension-repo.json
<prefix>/<duckdb_version>/<platform>/<name>.duckdb_extension.gz
<prefix>/<name>/<extension_version>/<duckdb_version>/<platform>/<name>.duckdb_extension.gz
```

The third path is only requested by
`INSTALL qdrant FROM veristamp VERSION '<extension_version>'`. Publish it for
pinned releases; publish the first for `INSTALL` without `VERSION`.

The prefix must not end in a slash. DuckDB concatenates it with a path that
already starts with `/` (`ExtensionUrlTemplate`).

Build the tree from a signed binary:

```bash
scripts/build-extension-repo.sh \
  build/release/qdrant.duckdb_extension \
  out/repository \
  keys/qdrant-release.pub.pem \
  keys/qdrant-reserve.pub.pem
```

The builder reads the name, DuckDB version, platform and ABI from the footer.
It refuses a binary whose last 256 bytes are all zero, because that build was
never signed. `EXTENSION_VERSION=<tag>` overrides the extension version used in
the versioned path; without it the version recorded in the footer is used.

Output for one platform:

```text
.well-known/duckdb-extension-repo.json
qdrant/<extension_version>/<duckdb_version>/<platform>/qdrant.duckdb_extension.gz
<duckdb_version>/<platform>/qdrant.duckdb_extension.gz
```

Run the builder once per platform into the same `out/repository`, then upload
that directory unchanged.

### Object headers

Do not set `Content-Encoding` on the `.gz` objects. DuckDB detects gzip from the
file bytes (`GZipFileSystem::CheckIsZip`), and DuckDB's own upload script does
not set the header either. A wrongly set `Content-Encoding: gzip` makes other
clients decompress the object before DuckDB sees it, and the signature check
then fails on the wrong bytes. `Content-Type: application/gzip` is fine.

## Which keys are checked

A valid signature is not enough: it has to come from the key set that matches
where the extension came from (`extension_helper.cpp`,
`GetTrustedPublicKeys`):

- Core keys: embedded in DuckDB. Also the fallback for any origin DuckDB does
  not recognize.
- Community keys: trusted only while `allow_community_extensions` is on.
- User-provided keys: the keys pinned for one repository, trusted only for
  extensions from that repository.

The consequence, verified against v2.0.0 source, is that **the pinned key only
counts when the extension is installed and loaded by repository name**. A bare
`LOAD` trusts only the core and community keys
(`extension_load.cpp`, `ResolveTrustedSignatureOrigin`). That includes `LOAD`
of an installed file, a local file, and the autoload path.

`scripts/build-extension-repo.sh` publishes both the release and the reserve
public key in `.well-known/duckdb-extension-repo.json`, so a client that pins
the file pins both at once.

## Rotation

There is no revocation and no expiry. The only way to rotate is to re-pin on
each client and re-sign the published files. Order matters:

1. Pin old and new keys on each client:
   `CREATE OR REPLACE EXTENSION REPOSITORY veristamp ... USING PUBLIC KEYS '<old>', '<new>';`
2. Re-sign and re-upload the extension with the new key (`FORCE INSTALL` picks
   it up).
3. On each client run `FORCE INSTALL qdrant FROM veristamp;`.
4. Only now remove the old key with another `CREATE OR REPLACE`.

Removing the old key before step 3 makes the next `LOAD` fail, because the
installed binary is still signed with the old key.

## CI

`.github/workflows/MainDistributionPipeline.yml` builds the platforms on every
PR and on `main`. A tag push that starts with `v` also runs the `publish` job,
which downloads every built artifact, signs it, builds the tree and uploads it.
There is no matrix in `publish`: whatever the distribution build produced is
what gets signed.

The job uses the raw OpenSSL path in `scripts/sign-extension.sh`, not DuckDB's
`scripts/extension-upload-single.sh`, for three reasons:

- Without `DUCKDB_DEPLOY_SCRIPT_MODE=for_real`, that script uploads nothing and
  still exits 0.
- It fails silently on the bash 3.2 that ships with macOS
  (`extra_upload_args[@]: unbound variable`).
- It assumes rclone and DuckDB's own layout; this repository already has a
  signer and a tree builder that run anywhere OpenSSL exists.

Uploads use the AWS CLI against an S3-compatible endpoint. The bucket, endpoint
and credentials are repository settings, never checked in:

| Name | Kind | Meaning |
| --- | --- | --- |
| `EXTENSION_SIGNING_KEY` | secret | PEM body of the RSA-2048 private key |
| `EXTENSION_REPO_ACCESS_KEY_ID` | secret | bucket write key id |
| `EXTENSION_REPO_SECRET_ACCESS_KEY` | secret | bucket write secret |
| `EXTENSION_REPO_ENDPOINT` | variable | S3 API endpoint |
| `EXTENSION_REPO_BUCKET` | variable | bucket name |

The upload uses `--content-type` only. It never passes `--content-encoding`.

## Failure table

Trimmed to the rows that apply to this repository.

| Statement | Keys checked | Result |
| --- | --- | --- |
| `INSTALL qdrant FROM veristamp`, then `LOAD qdrant FROM veristamp` | pinned | works |
| `INSTALL AND LOAD qdrant FROM veristamp` | pinned | works |
| `INSTALL AND LOAD qdrant FROM 'veristamp'` | pinned install, core on load | installs, then `not found` |
| `INSTALL qdrant FROM 'https://<host>'` | core | invalid signature |
| `SET custom_extension_repository`, then `INSTALL qdrant` | core | invalid signature |
| `INSTALL 'https://<host>/.../qdrant.duckdb_extension.gz'` | core | invalid signature |
| `LOAD './qdrant.duckdb_extension'` | core | invalid signature unless `-unsigned` |
| `LOAD qdrant` | core or community | not found |

## What this repository does not test

- A real `INSTALL` from the published bucket. No bucket or domain exists yet.
- `s3://` repository prefixes and private buckets. The intended setup is a
  public HTTPS prefix.
- The `C_STRUCT` stable-ABI copy-forward. This build is `C_STRUCT_UNSTABLE`.

## References

- DuckDB docs, [Extension Repositories](https://duckdb.org/docs/2.0/extensions/extension_repositories)
- DuckDB docs, [Securing Extensions](https://duckdb.org/docs/2.0/operations_manual/securing_duckdb/securing_extensions)
- `duckdb/duckdb` v2.0.0: `scripts/compute-extension-hash.sh`,
  `scripts/extension-upload-single.sh`,
  `src/main/extension/extension_load.cpp`,
  `src/main/extension/extension_install.cpp`,
  `src/main/extension/extension_install_dynamic.cpp`,
  `src/main/extension/extension_helper.cpp`

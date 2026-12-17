# Signing keys

These are the **public** keys for the `veristamp` extension repository intended
to be served at `https://srimon12.github.io/duckdb-qdrant-extension`. The private
keys are not in this repository and must never be committed.

| File | Role | SHA-256 fingerprint (DER) |
| --- | --- | --- |
| `qdrant-release.pub.pem` | signs release builds | `sha256:895450d57a8701ba79c91117ed9193a5f9b427fc83c2d57293199df8d37da594` |
| `qdrant-reserve.pub.pem` | reserve for rotation | `sha256:672f5a4cae38524a01904c863172a544b07a2dba8ca5911f3acec8e8f381a0b5` |

The release private key is stored only as the GitHub Actions secret
`EXTENSION_SIGNING_KEY`. The reserve private key stays offline. The publish
workflow does not contain either private key; `scripts/build-extension-repo.sh`
verifies every signed build against these public keys before publishing, so a
mismatched secret stops the release.

A client that runs `CREATE EXTENSION REPOSITORY` without `USING PUBLIC KEYS`
pins whatever
`.well-known/duckdb-extension-repo.json` serves. Compare the fingerprints that
`CREATE EXTENSION REPOSITORY` prints against the table above. Pin both keys
inline if you want to skip that trust-on-first-use step:

```sql
SET allow_extension_repositories = 'allowed';
CREATE EXTENSION REPOSITORY veristamp
    WITH PREFIX 'https://srimon12.github.io/duckdb-qdrant-extension'
    USING PUBLIC KEYS
        '<contents of qdrant-release.pub.pem>',
        '<contents of qdrant-reserve.pub.pem>';
```

Confirm a file here with:

```bash
openssl pkey -pubin -in keys/qdrant-release.pub.pem -outform DER | openssl dgst -sha256
```

Rotation has no revocation or expiry: the only path is to pin both keys, re-sign
and re-publish, `FORCE INSTALL`, then remove the old key. See
[`docs/signed-repository.md`](../docs/signed-repository.md#rotation).

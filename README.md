# DuckDB extension for Qdrant

Qdrant retrieves. DuckDB filters, joins, and aggregates the rows. One SQL session does both.

The extension speaks gRPC through `qdrant-client` 1.20.0, targets Qdrant 1.20.4, and loads in DuckDB `v2.0.1`. The release workflow is configured to sign release builds and publish them from a custom extension repository at `https://srimon12.github.io/duckdb-qdrant-extension` once a `v*` tag is pushed. No release tag or GitHub Pages deployment has been performed yet; repository installs do not need `-unsigned`.

## Install

DuckDB `v2.0.1` only. The binary ABI is `C_STRUCT_UNSTABLE`, so it is rebuilt and re-signed for each DuckDB release and does not load in any other version. Get the 2.0.1 CLI with `curl -fsSL https://install.duckdb.org | sh` and check that `duckdb --version` prints `v2.0.1`.

The repository is a static file tree intended to be served by GitHub Pages. Pushing a `v*` tag runs the publish job in the `Main Extension Distribution Pipeline` workflow; no tag has been pushed yet, so the prefix below returns `404` until the release steps are run. If the prefix returns `404`, GitHub Pages is not enabled with Source **GitHub Actions** yet, or no release tag has been pushed. Maintainers can follow [Releasing](docs/signed-repository.md#releasing).

Register the repository and pin both keys once per machine. No clone or build is needed:

```sql
SET allow_extension_repositories = 'allowed';
CREATE EXTENSION REPOSITORY veristamp
    WITH PREFIX 'https://srimon12.github.io/duckdb-qdrant-extension'
    USING PUBLIC KEYS
        '-----BEGIN PUBLIC KEY-----
MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAmQplT5A2Z6aDr41MaH6m
gQCA+9KG8+Fk8IeQBiBc2tr+zMJ3xat4OIkie13PBCncDzOS18hMxFPmzGg7a9so
LCbBi9iOKSOxDgyDhu5M4IBay9ZiTIGaCNcM+GNG7Oohl4ODXB1NXozrzmBoi3EK
trUft5c4Ab0k+sAF14zg+SHrplbeqonbI4aX45qEHlHoiOgFrk2lnU8tfz3HIsLe
b/RPM5l1Nj9i6kSV3Qc/lq9jHaJ6DrWZFVtIFvQTn3Ffzq+e8Ao6joC8ptf/sVJl
9wzYq/Yx6kFGoonn1AhrFnYpwXC92rhiamDZAXBU4/QGW8uYv53op+VEX78Tm+UJ
UwIDAQAB
-----END PUBLIC KEY-----',
        '-----BEGIN PUBLIC KEY-----
MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAv952hCdQfVoXZ5CGx6Jy
Riv5TMdqoYpejIRMGsRMIIl5odIlIz8On7GTuyBGEO3frTKQWalBAmAU3y2VWdi4
LuEU4fcj8rPmXhefPwT/vEEqOYW8oxR5HPry8MeJ3cMt6dxqGoJgGprPflG5PMMQ
3UUNsTxKbf4NUl4i1RaSdt/tOEfM5wopVLiWI9eeFNIvpklhKrzouFxNYiwNbw0v
nRGUgvdIyI9ncP+WKsyLWKonskHnGzaSSc7TIzBRSyCBP2JW/3kVdc2oQDbKLuSg
pk8XYlwJytms4SsCYp97tHFOrAD1yJk/vPCwKQPqS0bQ+L7YbMs/rUi69Mj1PffE
nwIDAQAB
-----END PUBLIC KEY-----';
```

`allow_extension_repositories` is `hosts` by default in DuckDB 2.0.1. Prefix registration requires the `'allowed'` opt-in. While a process is running the setting can only be tightened (`hosts` to `allowed` to `hosts_only` to `forbidden`), never loosened. The setting is not persisted.

Instead of pasting the keys, you can let DuckDB fetch `.well-known/duckdb-extension-repo.json`. Then compare the fingerprints printed by `CREATE` with this table:

```sql
SET allow_extension_repositories = 'allowed';
CREATE EXTENSION REPOSITORY veristamp
    WITH PREFIX 'https://srimon12.github.io/duckdb-qdrant-extension';
```

| Key | SHA-256 fingerprint (DER) |
| --- | --- |
| release | `sha256:895450d57a8701ba79c91117ed9193a5f9b427fc83c2d57293199df8d37da594` |
| reserve | `sha256:672f5a4cae38524a01904c863172a544b07a2dba8ca5911f3acec8e8f381a0b5` |

Without inline keys, whoever can write to the repository at that moment chooses the key. Pinning both keys from the start is the only cheap path to rotation, because there is no revocation or expiry. The public keys also live in [keys/](keys/).

Install and load by repository name:

```sql
SET allow_extension_repositories = 'allowed';
INSTALL AND LOAD qdrant FROM veristamp;
```

In DuckDB 2.0.1 the repository name can be quoted or unquoted when it is already registered. Later sessions only need an explicit load, with no opt-in and no network:

```sql
LOAD qdrant FROM veristamp;
```

Check the installed build:

```sql
SELECT extension_name, loaded, install_mode, installed_from, signature_key_fingerprint
FROM duckdb_extensions()
WHERE extension_name = 'qdrant';
```

`install_mode` is `REPOSITORY`, `installed_from` is `veristamp`, and `signature_key_fingerprint` is the key that verified the build.

### What does not work

- **A bare `LOAD qdrant` fails** with `not found`. Repository extensions install under `~/.duckdb/extensions/v2.0.1/<platform>/repositories/veristamp/`, and a plain load does not look there. Autoloading does not find them either.
- **A local file is checked against DuckDB's core keys.** `LOAD './qdrant.duckdb_extension'` fails unless DuckDB was started with `-unsigned`, which also disables the check for every other extension in that session.
- **`custom_extension_repository` does not use the pinned key.** It verifies against the core keys and fails with `Invalid signature`.
- **Host-based registration cannot address a GitHub Pages project path.** `CREATE EXTENSION REPOSITORY srimon12.github.io` reads `.well-known/duckdb-extension-repo.json` at the domain root, which is shared by all GitHub Pages sites. Use the prefix form above. On a custom domain whose root you control, the same metadata file carries `version`, `repository_url`, and `signature_keys`, so host registration works.
- **`UPDATE EXTENSIONS` has limits.** DuckDB 2.0.1 includes repository installs in `UPDATE EXTENSIONS`, but `UPDATE EXTENSIONS (qdrant)` does not find them. A loaded extension cannot be replaced on Windows until the process exits. Use an explicit reinstall instead:

```sql
SET allow_extension_repositories = 'allowed';
FORCE INSTALL qdrant FROM veristamp;
```

Trust is per machine: pinned keys live in `~/.duckdb/extension_repositories/veristamp.duckdb_extension.repo.json`. Every `$HOME` and container image needs its own `CREATE`. `CREATE EXTENSION REPOSITORY IF NOT EXISTS` makes that idempotent. To rotate keys, follow [Rotation](docs/signed-repository.md#rotation).

### If install fails

| Statement | Keys checked | Result |
| --- | --- | --- |
| `INSTALL qdrant FROM veristamp`, then `LOAD qdrant FROM veristamp` | pinned | works |
| `INSTALL AND LOAD qdrant FROM veristamp` | pinned | works |
| `LOAD qdrant FROM veristamp` in a later session | pinned | works |
| `INSTALL AND LOAD qdrant FROM 'veristamp'` after registration | pinned | works in 2.0.1 |
| `INSTALL qdrant FROM 'https://<host>'` | core | invalid signature |
| `SET custom_extension_repository`, then `INSTALL qdrant` | core | invalid signature |
| `INSTALL 'https://<host>/.../qdrant.duckdb_extension.gz'` | core | invalid signature |
| `LOAD './qdrant.duckdb_extension'` | core | invalid signature unless `-unsigned` |
| `LOAD qdrant` | core or community | not found |

An error path ending in `qdrant.duckdb_extension` rather than `.duckdb_extension.gz` does not mean you uploaded the wrong file. DuckDB retries without the suffix after a missing `.gz` and reports that URL. Over `https://`, a TLS failure produces the same `Failed to install remote extension` message as a missing file. Over `https://`, DuckDB autoinstalls `httpfs` from core on first use. Check the exact URL with `curl` before changing anything.

A host registration tries `https://host/.well-known/duckdb-extension-repo.json` and requires a verified certificate. An `http://` prefix does not follow redirects. An `https://` prefix needs `httpfs` on first use.

### Verify the repository files yourself

```bash
curl -I https://srimon12.github.io/duckdb-qdrant-extension/v2.0.1/linux_amd64/qdrant.duckdb_extension.gz
curl -I https://srimon12.github.io/duckdb-qdrant-extension/.well-known/duckdb-extension-repo.json
curl -fsS https://srimon12.github.io/duckdb-qdrant-extension/.well-known/duckdb-extension-repo.json
```

Both paths should return `200`. The `.gz` response must **not** carry `Content-Encoding`. DuckDB detects gzip from the file bytes; the header only gets in the way. The metadata file contains `version: 1`, `repository_url`, and the PEM keys.

Compare the key you pinned with the key served by the repository and check repository checksums:

```bash
curl -fsS https://srimon12.github.io/duckdb-qdrant-extension/SHA256SUMS
openssl pkey -pubin -in keys/qdrant-release.pub.pem -outform DER | openssl dgst -sha256
```

The digest must match `895450d...da594` and every fingerprint `CREATE EXTENSION REPOSITORY` printed. `SHA256SUMS` records a transport checksum of every repository object; authenticity comes from the RSA signature that DuckDB verifies at `INSTALL` and every `LOAD` against the pinned key. To check one download:

```bash
curl -fsS -o qdrant.duckdb_extension.gz \
  https://srimon12.github.io/duckdb-qdrant-extension/v2.0.1/linux_amd64/qdrant.duckdb_extension.gz
sha256sum qdrant.duckdb_extension.gz
# Compare with the matching line in SHA256SUMS.
```

If the URL returns `404`, check the path for the DuckDB version and platform of the client. A client on another DuckDB version asks for another directory and fails with the same message.

## Build locally

A local build is not signed, so it needs `-unsigned`. That disables signature checks for every extension in that session, which is why it is not the install path.

```text
make configure
make debug
duckdb -unsigned -cmd "LOAD 'build/debug/extension/qdrant/qdrant.duckdb_extension';"
```

Wasm is not a target. The distribution workflow excludes `wasm_mvp`, `wasm_eh`, and `wasm_threads`, because `tokio`/`mio` do not build for `wasm32`. It also excludes `linux_amd64_musl`.

Maintainers sign a release build and build the repository tree with:

```bash
make sign SIGNING_KEY=/path/to/signing_key.pem
make repo
```

`make repo` writes `out/repository` with the metadata file, the latest paths, and the versioned paths. Set `REPOSITORY_URL` to override the default Pages prefix. Signing uses OpenSSL only; see [docs/signed-repository.md](docs/signed-repository.md) for the footer format, the signing hash, the tree layout, key rotation, and the release checklist. Public keys and fingerprints are in [keys/](keys/).

## CI

`Main Extension Distribution Pipeline` builds `windows_amd64` and `linux_amd64` on a pull request in reduced CI mode, and also `linux_arm64`, `osx_arm64`, and `windows_amd64_mingw` on `main`. It pins `duckdb/extension-ci-tools` to the same commit as the submodule and builds against DuckDB `v2.0.1`. `Rust checks` runs fmt, clippy, the unit tests, and `scripts/test-signing.sh`. `Signed repository end-to-end` takes the built `linux_amd64` artifact and runs `scripts/test-repository-e2e.sh` with the DuckDB 2.0.1 CLI, covering wrong-key rejection, keyless repository registration, install, load, fingerprint match, tampered-byte rejection, and bind-time SQL checks for settings validation, API-key redaction, default write denial, raw-request whitelist errors, typed field validation, and the point budget. `Live Qdrant` starts `qdrant/qdrant:v1.20.4` as a service container and runs the live test.

A tag push starting with `v` also runs the `publish` job. It downloads every built platform artifact, signs each one with the `EXTENSION_SIGNING_KEY` secret, builds the repository tree, verifies every signature against `keys/qdrant-release.pub.pem` or `keys/qdrant-reserve.pub.pem`, writes `.nojekyll` and `SHA256SUMS`, and deploys GitHub Pages. No bucket or private key is stored in the repository. Enable Settings -> Pages -> Source: GitHub Actions once before the first tag. Set the repository variable `EXTENSION_REPO_URL` only if a custom domain replaces the default Pages prefix. The signing key secret must match the release or reserve public key; the builder refuses a signature from any other key.

## Settings

A named argument on a call overrides the setting for that call. `timeout_secs := 0` means "use the setting".

```sql
SET qdrant_url = 'http://localhost:6334';
SET qdrant_api_key = '';
SET qdrant_timeout_secs = 30;
SET qdrant_with_payload = true;
SET qdrant_allow_hosts = '';            -- host, host:port, or *.domain entries
SET qdrant_allow_insecure_http = false; -- non-loopback http:// needs true
SET qdrant_ca_cert_path = '';           -- extra PEM CA bundle for https
SET qdrant_proxy = '';                  -- http://host:port HTTP CONNECT proxy
SET qdrant_allow_writes = false;        -- read-only by default
SET qdrant_max_points = 100000;         -- per-call row budget; 0 disables
SET qdrant_deadline_ms = 300000;        -- overall call deadline; 0 disables
SET qdrant_max_request_bytes = 8388608; -- max encoded gRPC request; 0 disables
SET qdrant_max_response_bytes = 67108864; -- max decoded gRPC response; 0 disables
SET qdrant_max_concurrent_calls = 8;    -- in-flight RPC cap; 0 disables
```

`qdrant_url` and `qdrant_api_key` default to `QDRANT_URL` and `QDRANT_API_KEY` at load. `qdrant_allow_hosts` defaults to `QDRANT_ALLOW_HOSTS` (or the older `QDRANT_ALLOWED_HOSTS` alias). `qdrant_allow_insecure_http`, `qdrant_allow_writes`, `qdrant_ca_cert_path`, and `qdrant_proxy` also read `QDRANT_ALLOW_INSECURE_HTTP`, `QDRANT_ALLOW_WRITES`, `QDRANT_CA_CERT_PATH`, and `QDRANT_PROXY` at load. An empty key sends no key.

`qdrant_api_key` is redacted: DuckDB stores and returns an opaque `qdrant-key-redacted:<n>` token, and the real key stays in a process-local registry. Setting the same key again reuses its token, re-setting the token is a no-op, and the registry is capped at 1024 distinct keys per process. The extension never writes the key into errors, logs, or `current_setting`; per-call `api_key` values are still part of your SQL text, so prefer the setting.

Endpoint checks reject non-`http(s)` schemes, credentials in the URL, query/fragment/path suffixes, port 0, hosts outside a non-empty `qdrant_allow_hosts`, and plaintext `http://` to non-loopback hosts unless `qdrant_allow_insecure_http = true`. Allowlist entries are `host`, `host:port`, `*.domain`, `*.domain:port`, or bracketed IPv6 (`[::1]:6334`); invalid ports, wildcards outside `*.domain`, and non-empty lists with no host (such as `,`) are rejected when the setting is applied. Hosts are normalized for case, trailing root dot, and IDNA. `https://` uses native roots plus `qdrant_ca_cert_path` when set (a PEM file with a valid `CERTIFICATE` block; invalid or missing bundles fail before connecting). `qdrant_proxy` (`QDRANT_PROXY`) routes gRPC over an HTTP CONNECT proxy without credentials; TLS is still negotiated end to end by tonic. The custom CA and TLS-over-proxy code paths are checked by configuration and unit tests, but not against a live TLS Qdrant in this repository's test suite, so verify them against your deployment. Writes (`qdrant_upsert`, `qdrant_upsert_one`) fail until `qdrant_allow_writes = true` (or `QDRANT_ALLOW_WRITES=1`). `qdrant_allow_writes` is a session-settable guard against accidental writes, not a privilege boundary: any SQL user who can run `SET` can enable it. Use Qdrant API keys/ACLs or restricted database access for real write control.

`qdrant_max_points` (default 100000, 0 disables) is checked at bind time and before paging and for `qdrant_upsert` batches. `qdrant_deadline_ms` (default 300000 ms, 0 disables) bounds the whole call, including slot waits, each RPC, and retries, and is checked between pages. `qdrant_max_request_bytes` (default 8 MiB, 0 disables) and `qdrant_max_response_bytes` (default 64 MiB, 0 disables) cap encoded requests and decoded responses before oversized payloads are serialized or buffered. `qdrant_max_concurrent_calls` (default 8, 0 disables) caps in-flight RPCs process-wide for a given limit value; waiting calls count toward the deadline. The per-RPC timeout remains `qdrant_timeout_secs` / `timeout_secs`. Rows are fetched into memory up to the point budget in pages of 128, then returned to DuckDB in chunks; a disabled budget removes that memory bound.

DuckDB's C API v2 exposes connection interrupt and progress calls, but the table-function `Context` passed to extensions has no connection handle or cancellation flag. Paged extension loops therefore cannot observe a SQL cancellation request until an RPC returns; use `qdrant_deadline_ms` and `timeout_secs` to bound work, and DuckDB may still finish the current chunk before stopping.

DuckDB's C API v2 has no secret-manager registration hook, so `CREATE SECRET ... TYPE qdrant` cannot be added without an upstream API change. It also has no storage/catalog `ATTACH` extension hook, so typed joins use the `qdrant_scan` table function instead of an attached catalog.

Search rows are always `id` VARCHAR, `score` DOUBLE, and `payload` VARCHAR. `id` is the decimal form of a numeric point id, or the UUID text. `payload` is one JSON object. `qdrant_batch` puts `query_index` BIGINT first, because one call answers many queries.

## Phases

| Phase | What it is | What it is not |
| --- | --- | --- |
| 0-1 | Nearest search, settings, errors, hybrid, named vectors | Recommend, scroll, writes |
| 2 | More retrieval on the same row shape | A write, a collection listing, or a scroll |
| 3 | Catalog, scroll, and a thin upsert | Another search mode |
| 1.20 | `qdrant_text`: BM25 on a payload index | A vector query |
| 1.20.2+ | `qdrant_batch`, `qdrant_hybrid_text`: one batch RPC, server-side dense+text fusion | A sparse model |

Full SQL for phase 2 is in [docs/phase-2.md](docs/phase-2.md). Full SQL for phase 3 is in [docs/phase-3.md](docs/phase-3.md). The workload design and a runnable end-to-end example are in [docs/real-world.md](docs/real-world.md) and [demo/](demo/). A short path from a running Qdrant to the batch and hybrid functions is in [docs/quickstart-batch-hybrid.md](docs/quickstart-batch-hybrid.md).

### Phase 0-1

`qdrant_query` is nearest neighbours. `qdrant_hybrid` prefetches one dense vector and one sparse vector, then fuses them with `rrf` or `dbsf`. `"using"` is the named vector, and it needs quotes because `USING` is a SQL keyword. `"limit"` needs quotes for the same reason. `"offset"` appears only on `qdrant_scroll`, where it is a point id, and needs quotes too.

```sql
SELECT * FROM qdrant_query(
  collection := 'articles',
  query := [0.1, 0.2, 0.3]::DOUBLE[],
  "limit" := 50,
  filter := '{"must":[{"key":"year","range":{"gte":2024}}]}',
  "using" := 'dense'
);

SELECT * FROM qdrant_hybrid(
  collection := 'docs',
  dense_query := [0.1, 0.2]::DOUBLE[],
  sparse_query := '{"indices":[1,42],"values":[0.22,0.8]}',
  fusion := 'rrf',
  dense_using := 'dense',
  sparse_using := 'sparse'
);
```

Filters use the Qdrant JSON shape: `must`, `should`, `must_not`, `min_should`, field `match`, field `range`, `has_id`, `is_empty`, `is_null`, `has_vector`, and `nested`. An unknown field is an error. It is not dropped.

`filter_sql` lowers a checked SQL-like expression to the same Qdrant filter, for callers that prefer not to write JSON. Pass either `filter` or `filter_sql`, not both. Supported predicates are `field = value`, `!=`/`<>`, `<`, `<=`, `>`, `>=`, `IN (...)`, `BETWEEN a AND b`, `IS [NOT] NULL`, `IS [NOT] EMPTY`, plus `AND`, `OR`, `NOT`, and parentheses. Field paths are ASCII identifiers with dots for nested keys; double-quoted field names handle reserved words, dots, or non-ASCII keys (`"and" = 1`, `"quoted key" = 'x'`). String literals use single quotes and `''` escaping. Malformed paths, missing `IN` closing parentheses, unterminated strings, and unknown operators are rejected before any RPC.

Semantics caveat: `filter_sql` predicates follow Qdrant filter logic, not SQL three-valued logic. `!=` and `NOT` also match points whose field is missing or null (for example, `NOT color = 'red'` matches points without `color`). Add an explicit `color IS NOT NULL` condition if you need SQL-like behavior; `IS NULL` and `IS EMPTY` follow Qdrant's definitions for missing/null and empty values.

```sql
SELECT * FROM qdrant_query(
  collection := 'articles',
  query := [0.1, 0.2, 0.3]::DOUBLE[],
  "limit" := 50,
  filter_sql := 'year >= 2024 AND color = ''blue'' AND tag IN (''news'', ''docs'')',
  "using" := 'dense',
  hnsw_ef := 128
);
```

`hnsw_ef` sets the dense HNSW beam size on nearest queries, dense batch/recommend/discover/context queries, the dense leg of hybrid queries, typed-scan nearest queries, and `qdrant_raw_query` `params.hnsw_ef` (default 0 keeps the server default). Pure BM25 text queries do not use HNSW; the parameter is accepted there for argument symmetry but does not change lexical ranking.

`qdrant_raw_query` is a checked JSON request form for the same controls; it validates keys and types before sending and caps `limit` at 128. The whitelist is intentionally narrow: `query` (vector, text, or `{text,k,b}`), `using`, `filter` or `filter_sql`, `limit`, `offset`, `score_threshold`, `hnsw_ef`, `params` (`hnsw_ef`, `exact`, `indexed_only`), `with_payload`, and `payload_fields`. Arbitrary request fields such as `lookup_from`, `shard_key`, MMR, formula, or recommend/discover objects are rejected. Non-finite or out-of-range floats (including vectors, `k`/`b`, and `score_threshold`) are rejected before the RPC:

```sql
SELECT id, score FROM qdrant_raw_query(
  collection := 'articles',
  request := '{"query":[0.1,0.2,0.3],"using":"dense","limit":5,"params":{"hnsw_ef":128,"exact":true},"filter_sql":"year >= 2024"}'
);
```

### Typed scan for joins

`qdrant_scan` returns typed payload columns for joins, `GROUP BY`, and filters. `fields` is `name TYPE, ...` or a JSON object; supported types are `VARCHAR`, `BIGINT`, `DOUBLE`, and `BOOLEAN`. Rows start with `_qdrant_id VARCHAR` and nullable `_qdrant_score DOUBLE` (NULL when scanning without a query vector). Pass a vector in `query` for nearest search, or leave it empty to scroll. Field names use dotted paths for nested payload objects (`meta.kind VARCHAR`); select such columns with SQL quotes (`"meta.kind"`). Names are matched case-insensitively for duplicates, and `_qdrant_id`/`_qdrant_score` are reserved. `using`, `score_threshold`, and `hnsw_ef` require a `query` vector; without one they are rejected instead of silently ignored. Projection pushdown fetches only the payload fields used by the query:

```sql
SELECT s.year, count(*) AS n
FROM qdrant_scan(
  collection := 'articles',
  fields := 'year BIGINT, color VARCHAR, title VARCHAR',
  filter_sql := 'year >= 2024',
  "limit" := 1000
) s
JOIN product_dim d ON s._qdrant_id = d.id
GROUP BY s.year
ORDER BY s.year;
```

Nested example:

```sql
SELECT _qdrant_id, "meta.kind"
FROM qdrant_scan(
  collection := 'articles',
  fields := 'year BIGINT, meta.kind VARCHAR',
  query := [0.1, 0.2]::DOUBLE[],
  "using" := 'dense',
  "limit" := 10
);
```

`qdrant_scan` also accepts `using`, `score_threshold`, `hnsw_ef`, `filter`, `filter_sql`, `url`, `api_key`, and `timeout_secs`. BIGINT conversion rejects values outside the signed 64-bit range instead of saturating them. `limit` (default 1000), `query`, `filter`, and `filter_sql` are evaluated by Qdrant before rows reach DuckDB. A SQL `WHERE` clause on the `qdrant_scan(...)` output is applied by DuckDB after at most `limit` rows have been fetched, so it filters only that fetched window; use `filter_sql` or `filter` for server-side filtering and raise `"limit"` if you need more candidates. `count(*)` with no projected payload columns still returns all rows without pulling payload fields; projection pushdown requests only payload fields used by the select list.

### Phase 2

Phase 2 is still a read. It adds the other universal-query forms, plus the controls that apply to every search.

- `qdrant_recommend` moves toward positive examples and away from negative ones. There is no target point.
- `qdrant_discover` starts at a target vector and uses context pairs as the direction.
- `qdrant_context` uses those pairs and has no target.
- `score_threshold` drops weaker hits.
- `payload_fields` keeps only the named payload keys. `[]` returns `{}`.
- A limit above 128 is fetched in pages of 128, then streamed into DuckDB chunks. `qdrant_hybrid` pages the server-side fused result with `offset` and raises its prefetch floor to the requested limit. Results were stable in tests; Qdrant does not contractually guarantee the order of fused score ties across pages.

```sql
SELECT id, score, payload->>'year'
FROM qdrant_recommend(
  collection := 'articles',
  positive := '[1, 2]',
  negative := '["3"]',
  strategy := 'average',
  "using" := 'dense',
  score_threshold := 0.2,
  payload_fields := 'year'
);
```

`strategy` is `average` (average vectors), `best` (best score), or `sum` (sum of scores). Positive input is an id list, a vector, or both. The same is true for negative input. At least one positive example is required.

### Phase 3

Phase 3 does not score vectors.

- `qdrant_collections` returns collection names.
- `qdrant_collection_info` returns status, point counts, segment count, and `created_at` (UTC, from Qdrant 1.20).
- `qdrant_scroll` walks points in id order. The row is `id`, `payload`. `offset` is a point id to start from, not a vector name and not a row number.

The upsert pair is frozen. `qdrant_upsert` and `qdrant_upsert_one` stay in the
code for tests and small writes. They are not a loader: a snapshot or the source
pipeline owns bulk load. Both are refused unless `SET qdrant_allow_writes = true`
(or `QDRANT_ALLOW_WRITES=1`).

```sql
SELECT * FROM qdrant_collection_info(collection := 'articles');
SELECT * FROM qdrant_scroll(collection := 'articles', "limit" := 100, "offset" := '10');
```

#### Lexical (Qdrant 1.20)

`qdrant_text` ranks a payload field by BM25. Qdrant 1.20 computes the score from
the full-text index, so there is no sparse vector and no sparse model. The field
needs a text index with scoring enabled:

```http
PUT /collections/articles/index?wait=true
{"field_name": "text", "field_schema": {"type": "text", "scoring": true}}
```

```sql
SELECT id, score, payload->>'title'
FROM qdrant_text(
  collection := 'articles',
  query := 'cashew granola bars',
  field := 'text',
  "limit" := 10,
  payload_fields := 'product_id,title,brand'
);
```

`field` defaults to `text`. The argument is a payload field name, not a vector
name. `filter`, `score_threshold`, `payload_fields`, and the connection
overrides work the same as on `qdrant_query`. The row is `id`, `score`,
`payload`.

`k` and `b` are the BM25 knobs. They default to `1.2` and `0.75`, which are also
Qdrant's defaults. Pass `'NaN'` or `0` to send no value and let the server's
scorer defaults apply. Named calls that predate the knobs keep working:

```sql
SELECT id, score, payload->>'title'
FROM qdrant_text(
  collection := 'articles',
  query := 'cashew granola bars',
  field := 'text',
  k := 1.5,
  b := 0.5,
  "limit" := 10
);
```

BM25 scores are unbounded and do not share a scale with cosine similarity.
Never compare the two numbers directly. Fuse by rank.

Dense and lexical ranks are not comparable. Fuse them by rank in SQL:

```sql
WITH dense AS (
  SELECT id, row_number() OVER (ORDER BY score DESC) AS r
  FROM qdrant_query(collection := 'articles', query := [...], "limit" := 50)
),
lex AS (
  SELECT id, row_number() OVER (ORDER BY score DESC) AS r
  FROM qdrant_text(collection := 'articles', query := 'cashew granola', "limit" := 50)
)
SELECT coalesce(d.id, l.id) AS id,
       coalesce(1.0 / (60 + d.r), 0) + coalesce(1.0 / (60 + l.r), 0) AS rrf
FROM dense d FULL OUTER JOIN lex l USING (id)
ORDER BY rrf DESC
LIMIT 10;
```

Or let Qdrant fuse the two legs on the server:

```sql
SELECT id, score, payload->>'title'
FROM qdrant_hybrid_text(
  collection := 'articles',
  dense_query := [...]::DOUBLE[],
  text_query := 'cashew granola bars',
  fusion := 'rrf',
  dense_using := 'dense',
  text_field := 'text',
  prefetch_limit := 100,
  "limit" := 10
);
```

`qdrant_hybrid_text` runs two prefetches, one dense vector and one
`TextQueryBuilder` on the payload field, and fuses them with `rrf` or `dbsf`.
There is no sparse model and no sparse vector. `text_field` names the payload
field, and that field needs the BM25 index above. `k` and `b` tune BM25 on the
text leg with the same defaults and bounds as `qdrant_text` (`1.2` and `0.75`;
`'NaN'` or `0` sends no value; `k >= 0`, `0 <= b <= 1`). The SQL fusion above
stays useful when you want the two ranked lists in DuckDB. A `limit` above 128
is paged with `offset`, and the prefetch floor rises to the requested limit.
Results were stable in tests; the order of fused score ties is not a Qdrant
guarantee.

#### Batch (Qdrant 1.20.2+)

`qdrant_batch` sends many queries in one `query_batch` RPC, with one filter for
all of them. Qdrant 1.20.4 keeps the same wire API. Rows are
`query_index BIGINT`, `id`, `score`, `payload`.

`queries` is a JSON string. Dense mode is an array of vectors, text mode is an
array of query strings. `mode` is `dense` or `text`. `using` names the vector in
dense mode; `field`, `k`, and `b` name the payload field and BM25 knobs in text
mode. The two modes reject each other's argument: `using` in text mode and a
non-default `field` in dense mode are errors, not ignored.

```sql
SELECT query_index, id, score, payload->>'year'
FROM qdrant_batch(
  collection := 'articles',
  queries := '[[0.1,0.2,0.3],[0.4,0.5,0.6]]',
  mode := 'dense',
  "using" := 'dense',
  "limit" := 10,
  payload_fields := 'year,title'
);

SELECT query_index, id, score, payload->>'title'
FROM qdrant_batch(
  collection := 'articles',
  queries := '["cashew granola bars","protein bars"]',
  mode := 'text',
  field := 'text',
  k := 1.2,
  b := 0.75,
  "limit" := 10
);
```

`limit` is one page per query, so it must be 128 or less. A larger value is an
error, not a paged scan. That is the v1 rule; paging per query is a later change.
The rows keep the server order inside each `query_index`.

A query with no hits contributes no rows. Join against your own query list with a
`LEFT JOIN` when every query id must survive:

```sql
SELECT q.query_id, b.id, b.score
FROM (VALUES (0, 114), (1, 2891)) AS q(query_index, query_id)
LEFT JOIN qdrant_batch(collection := 'articles', queries := '[[0.1,0.2],[0.3,0.4]]',
                       mode := 'dense', "using" := 'dense', "limit" := 10) b
  ON b.query_index = q.query_index;
```

## Out of scope

Collection create and delete, point delete, payload updates, shard and cluster admin, grouping, facets, formula queries, MMR, and returning vectors from a search or scroll. Those stay in Qdrant or need a later phase.

## Tests

`cargo test --workspace` runs the parser, settings, filter lowering, raw-request, and timestamp tests. It skips the live test unless `QDRANT_TEST_URL` is the gRPC address.

```text
$env:QDRANT_TEST_URL = 'http://127.0.0.1:6334'
cargo test -p qdrant_core --lib live_qdrant_120
```

Signing and repository checks run without Qdrant:

```bash
bash scripts/test-signing.sh
DUCKDB_CLI=/path/to/duckdb bash scripts/test-repository-e2e.sh build/debug/extension/qdrant/qdrant.duckdb_extension
```

The live test creates a throwaway collection, runs phase 2, phase 3, BM25,
`qdrant_batch` dense and text parity against the single-query calls, and
`qdrant_hybrid_text` (including BM25 `k`/`b`), then deletes the collection. It
also checks fused paging past 128 rows, `hnsw_ef` across dense arms,
`filter_sql` lowering and missing-field semantics, `qdrant_raw_query`, typed
`qdrant_scan` with nested payload paths, projection, zero-column projection, and
missing-field filters, the point and message-size budgets, and that a batch
limit above 128 fails. The signed repository end-to-end script additionally
checks settings defaults and validation, API-key redaction and token reuse,
default write denial, upsert budget, raw-request whitelist errors, typed field
validation, invalid CA and deadline errors, and bind-time budget errors with a
real DuckDB 2.0.1 CLI, using a temporary home directory so it leaves no state
behind.

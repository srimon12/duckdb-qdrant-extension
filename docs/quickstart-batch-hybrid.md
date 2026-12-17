# Quickstart: batch queries and dense + BM25 fusion from SQL

This page gets you from a running Qdrant to the batch and hybrid retrieval
functions added in the 1.20.2 change, plus the BM25 knobs on `qdrant_text`,
using one DuckDB session. It is written for someone who has never built this
extension before.

If you want the measured demo with a real corpus, use
[`demo/README.md`](../demo/README.md) instead. This page is the short path.

## What you need

| Piece | Version | Why |
| --- | --- | --- |
| Qdrant server | 1.20.4 | BM25 text search needs 1.20+; 1.20.4 is the current patch release |
| DuckDB | 2.0.1 | the extension loads only in this version; the published repository build is signed |
| DuckDB extension | signed repository (after release) | install with SQL below; no clone or Rust build |

A Qdrant collection with a dense vector named `dense` is assumed below. Named
vectors are optional for `qdrant_batch`, but the examples use one.

## Install and load

Start DuckDB 2.0.1 (`duckdb --version` must print `v2.0.1`). Register the
signed repository once per machine and install the extension:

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

INSTALL AND LOAD qdrant FROM veristamp;
```

If the repository URL returns `404`, Pages has not been enabled or no release
tag has been published yet; see the [main README](../README.md#install) for the
keyless variant and verification steps. In later sessions load with
`LOAD qdrant FROM veristamp;`.

Inside the shell:

```sql
SET qdrant_url = 'http://localhost:6334';
SET qdrant_api_key = '';
```

`qdrant_api_key` defaults to `QDRANT_API_KEY`. An empty key sends no key, and the
extension never writes the key into an error message. `current_setting('qdrant_api_key')`
returns an opaque process-local token, not the key. Use `SET qdrant_ca_cert_path`,
`SET qdrant_proxy` (`http://host:port` HTTP CONNECT), and `SET qdrant_allow_hosts`
for endpoint controls. Plaintext `http://` to a non-loopback host is rejected
unless `SET qdrant_allow_insecure_http = true`. Writes stay disabled until
`SET qdrant_allow_writes = true`; that setting is a session-settable guard
against accidental writes, not a privilege boundary. `qdrant_max_points`,
`qdrant_deadline_ms` (default 300000 ms; 0 disables), the message byte budgets,
and the concurrency cap bound large calls.

## Turn on BM25 for one payload field

`qdrant_text`, text mode in `qdrant_batch`, and `qdrant_hybrid_text` all read a
full-text index with scoring enabled. A text index without `scoring` is not
enough. Create it over REST, because collection and index lifecycle are not part
of the extension:

```http
PUT /collections/articles/index?wait=true
Content-Type: application/json

{"field_name": "text", "field_schema": {"type": "text", "scoring": true}}
```

Point the field at whatever holds the searchable text. Qdrant computes the BM25
statistics from the indexed payload, so the text has to be in the payload, not
only in the vector source.

## 1. Many queries, one RPC

`qdrant_batch` sends one `query_batch` RPC. One filter applies to every query.
`queries` is a JSON string: an array of vectors in dense mode, an array of
strings in text mode.

```sql
SELECT q.query_id, b.id, b.score, b.payload->>'title' AS title
FROM qdrant_batch(
       collection := 'articles',
       queries := '[[0.1,0.2,0.3],[0.4,0.5,0.6]]',
       mode := 'dense',
       "using" := 'dense',
       "limit" := 10,
       payload_fields := 'title,year') b
JOIN (VALUES (0, 114), (1, 2891)) AS q(query_index, query_id)
  ON q.query_index = b.query_index;
```

Rows are `query_index BIGINT, id, score, payload`. `query_index` is the position
in your input array. A query with no hits adds no rows, so start from your query
list with a `LEFT JOIN` when every query id must survive.

Text mode is the same call with strings:

```sql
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

`"limit"` must be 128 or less. A larger value is an error, not a paged scan:

```text
Invalid Input Error: limit 130 is above 128; qdrant_batch returns one page per query in v1
```

## 2. Dense plus BM25, fused by Qdrant

`qdrant_hybrid_text` runs a dense prefetch and a BM25 text prefetch, then fuses
them on the server with RRF or DBSF. No sparse model, no sparse vector.

```sql
SELECT id, score, payload->>'title' AS title
FROM qdrant_hybrid_text(
  collection := 'articles',
  dense_query := [0.1,0.2,0.3]::DOUBLE[],
  text_query := 'cashew granola bars',
  fusion := 'rrf',
  dense_using := 'dense',
  text_field := 'text',
  prefetch_limit := 100,
  k := 1.5,
  b := 0.5,
  "limit" := 10
);
```

`prefetch_limit` is the candidate pool for each leg. It must be at least
`limit + offset`; the extension raises the floor to the requested limit when it
pages. `k` and `b` tune BM25 on the text leg with the same defaults and bounds as
`qdrant_text` (`1.2` and `0.75`; `'NaN'` or `0` sends no value).

## 3. BM25 knobs on `qdrant_text`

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

`k` defaults to 1.2 and `b` to 0.75, which are Qdrant's defaults. Passing `'NaN'`
or `0` sends no value, so the server default applies. The trade-off: Qdrant
allows `k` of 0 or greater and `b` from 0 to 1, so `k := 0` and `b := 0` cannot
be expressed through this function. Use the default or a value above zero.

BM25 scores are unbounded and do not share a scale with cosine similarity. Fuse
by rank, or let Qdrant fuse. Never add the two raw scores.

## 4. Collection info, including creation time

```sql
SELECT status, points_count, segments_count, created_at
FROM qdrant_collection_info(collection := 'articles');
```

`created_at` is UTC and comes from Qdrant 1.20+. It is `NULL` when the server
sent no timestamp, which happens on older Qdrant versions, or when the value is
before the Unix epoch. `NULL` does not mean the column is missing.

`qdrant_query`, `qdrant_text`, `qdrant_hybrid`, `qdrant_hybrid_text`,
`qdrant_batch`, `qdrant_recommend`, `qdrant_discover`, and `qdrant_context`
accept `filter_sql` (SQL-like payload predicates lowered to Qdrant filters) and
`hnsw_ef` (dense HNSW beam size; applied to dense legs and ignored by pure BM25
ranking) at the end of their named arguments. For typed joins and `GROUP BY`,
use `qdrant_scan(collection := 'articles', fields := 'title VARCHAR, year BIGINT', "limit" := 1000)`;
it returns `_qdrant_id`, nullable `_qdrant_score`, and typed payload columns with
projection pushdown and dotted nested payload paths. See the
[main README](../README.md#settings) for the safety settings and the checked
`qdrant_raw_query` JSON form.

## SQL syntax note

DuckDB named arguments whose names are SQL keywords must be quoted: `"using"`,
`"limit"`, `"offset"`. `limit := 10` is a syntax error. Every example here uses
the quoted form.

## Limits you should know before you rely on it

- `qdrant_batch` returns one page per query. `limit` above 128 is an error.
- `qdrant_batch` has no per-query filter. One filter applies to the batch.
- `qdrant_scan` SQL `WHERE` filters only the rows fetched up to `limit`; use
  `filter_sql`/`filter` for server-side filtering.
- Fused paging sets `offset` with one prefetch pool. Results were stable in
  tests, but Qdrant does not guarantee the order of fused score ties, so a tie
  on a page boundary can repeat or skip a point.
- A filter on an unindexed payload field fails in strict mode with
  `Index required but not found`. That is Qdrant, not the extension. Create the
  payload index first. Without strict mode the filter still runs, just slower.
- The extension does not embed text. Vectors come from your model.

## What the demo measured

These numbers are a frozen run from 2026-11-18 on Qdrant 1.20.2 and DuckDB
2.0.0; they have not been re-measured on Qdrant 1.20.4 / DuckDB 2.0.1. The SQL
shape is unchanged.

The repository's ESCI demo restores a published snapshot of 164,900 products
with 384-dimensional `multilingual-e5-small` vectors, then scores four runs over
the first 50 judged queries in file order, out of 8,956, at nDCG@10:

| Run | nDCG@10 |
| --- | --- |
| dense + BM25, fused by Qdrant (RRF, prefetch 100) | 0.2962 |
| BM25 only, `qdrant_batch` text mode | 0.2858 |
| dense + BM25, fused in DuckDB SQL over two top-10 lists (RRF k=60) | 0.2846 |
| dense only, `qdrant_batch` dense mode | 0.2396 |

Dense recall@10 against an exact DuckDB scan was 0.868. Gains follow the ESCI
scale (E=1.0, S=0.1, C=0.01, I=0) and unjudged products count as irrelevant.

Read this as a demo, not a benchmark: the first 50 judged queries in file order
out of 8,956, one run per configuration, no significance test. The two fusion
arms also used different RRF constants, so do not read the 0.0016 gap as
server-side fusion beating SQL fusion.

Batch parity is a separate, narrower result: the same 50 dense queries at
`"limit" := 10`, with the same payload fields, returned the same
`(query, id, score)` rows through one `qdrant_batch` call as through 50 separate
`qdrant_query` calls, with zero differences. That is a correctness and
round-trip result. The demo did not time either path, so it is not a throughput
claim.

## Reproduce the demo

```bash
docker compose -f demo/compose.yaml up -d
python demo/qdrant_setup.py
uv run --with sentence-transformers --with pyarrow demo/embed.py --limit 50
make configure && make debug
```

Then follow [`demo/README.md`](../demo/README.md) in order: `demo/inspect.sql`,
`demo/local.sql`, `out/topk.sql`, `out/text_topk.sql`, `out/hybrid.sql`,
`out/exact.sql`, `demo/fuse.sql`, `demo/evaluate.sql`, `demo/decide.sql`, and
`demo/report.py`. The design notes and the full verification status are in
[`docs/real-world.md`](real-world.md).

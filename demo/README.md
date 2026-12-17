# Real-world demo: ESCI products, Qdrant 1.20.4, DuckDB 2.0.1

One corpus, one embedding model, two engines:

- **Qdrant 1.20.4** serves filtered dense ANN and BM25 over the payload index.
- **DuckDB 2.0.1** joins, aggregates, computes nDCG and recall, and holds a local
  duck-vss HNSW index for offline work.
- **Same ids and same model** on both sides, so results are comparable row by
  row.

Corpus: [`Qdrant/esci-products-multilingual-e5-small-embeddings`](https://huggingface.co/datasets/Qdrant/esci-products-multilingual-e5-small-embeddings),
164,900 Amazon ESCI products, 384-dimensional `intfloat/multilingual-e5-small`
embeddings, plus 8,956 judged queries.

- Qdrant publishes a ready-made snapshot: `https://snapshots.qdrant.io/esci-products.snapshot`.
  It includes the payload indexes, including BM25 on `text`, and needs Qdrant
  1.20 or later.
- The Hugging Face dataset publishes the same rows as parquet. That copy feeds
  the DuckDB side. Joining on `id`/`product_id` is valid because both come from
  the same generation run.

Snapshot recovery is REST-only in Qdrant, so it uses a small script. Every
query after it goes through the extension.

## Prerequisites

- Docker with Compose
- DuckDB **v2.0.1** CLI (the extension loads only in that version)
- Python 3.10+ and `uv` (`pip install uv`)
- About 4 GB free: 460 MB parquet, the snapshot, the Qdrant volume, the local
  DuckDB file, PyTorch, and the embedding model
- Build tools for the extension (`make configure && make debug`)

## 1. Start Qdrant 1.20.4

```bash
docker compose -f demo/compose.yaml up -d
```

## 2. Restore the published snapshot

```bash
python demo/qdrant_setup.py
```

Defaults: REST `http://localhost:6333`, collection `esci-products`, snapshot
`https://snapshots.qdrant.io/esci-products.snapshot`. The script waits for
readiness, calls `PUT /collections/esci-products/snapshots/recover`, then polls
until the collection is `green` and prints counts, vectors, and payload
indexes.

Useful flags:

```bash
python demo/qdrant_setup.py --skip-recover      # report only
python demo/qdrant_setup.py --snapshot file:///data/other.snapshot --collection other
```

Qdrant downloads an `https` snapshot itself. To download it to disk first, use
the Compose mount (`demo/snapshots` on the host is `/snapshots` in the
container):

```bash
mkdir -p demo/snapshots
curl -L -o demo/snapshots/esci.snapshot https://snapshots.qdrant.io/esci-products.snapshot
python demo/qdrant_setup.py --snapshot file:///snapshots/esci.snapshot
```

With a native Qdrant process, pass the host path instead, for example
`file:///C:/data/esci.snapshot`.

Expect `dense=384 Cosine` and a `text` payload index. The `text` index has
BM25 scoring enabled; the script prints `scoring bm25` and says so explicitly,
because `qdrant_text`, `qdrant_batch` text mode, and `qdrant_hybrid_text` need
it. Inspecting the restored collection comes after the extension build, in Act 1
below.

## 3. Embed the evaluation queries

```bash
uv run --with sentence-transformers --with pyarrow demo/embed.py --limit 50
```

This downloads `queries.jsonl` from the dataset, embeds the first 50 judged
queries with the dataset's own model using the `query: ` prefix, and writes the
files below. FastEmbed does not ship `intfloat/multilingual-e5-small`, so this
uses sentence-transformers and downloads PyTorch on the first run.

| File | Contents |
| --- | --- |
| `out/queries.parquet` | `query_id`, `query`, `embedding` |
| `out/judged.parquet` | `query_id`, `product_id`, gain (`E`=1, `S`=0.1, `C`=0.01, `I`=0) |
| `out/topk.sql` | dense top-10 per query, one `qdrant_batch` RPC |
| `out/text_topk.sql` | BM25 top-10 per query, one `qdrant_batch` RPC |
| `out/hybrid.sql` | dense + BM25 fused on the server with `qdrant_hybrid_text` |
| `out/exact.sql` | exact top-10 per query from the local `products` table |
| `out/hnsw.sql` | one literal query for the duck-vss index |
| `out/demo.sql` | readable dense, BM25, and hybrid results for three queries |

The 50 dense queries go to Qdrant in one `query_batch` RPC, and the 50 BM25
queries in another. `query_index` joins a row back to its `query_id` inside
DuckDB. The hybrid file is one call per query, because a hybrid call pairs one
vector with one text query.

The extension scores vectors; it does not embed text. Embedding stays in a
client process so the model, prefix, and normalization are explicit and the
same vector can be used by Qdrant and DuckDB.

## 4. Build the extension

New users can skip the local build and install the signed hosted extension instead; see the
[main README](../README.md#install). The demo commands below load the local debug binary with
`-unsigned` for development.

```bash
make configure
make debug
```

On Windows, `make` needs a Python on `PATH`. If `make configure` fails with
`Python was not found`, create the venv first and point `make` at it:

```powershell
uv venv configure/venv --python 3.13
uv pip install --python configure/venv/Scripts/python.exe duckdb==2.0.1
make configure
make debug PYTHON_BIN=configure/venv/Scripts/python.exe
```

The DuckDB CLI v2.0.1 asset is
`duckdb-cli-windows-amd64.tar.gz` (or the Linux equivalent) from the
[DuckDB v2.0.1 release](https://github.com/duckdb/duckdb/releases/tag/v2.0.1).

The loadable file is
`build/debug/extension/qdrant/qdrant.duckdb_extension`.

### Act 1: inspect what was restored

The extension must be built first. This reads the collection back through SQL:
status, point counts, segment count, `created_at`, and a three-row payload
sample. The payload index list comes from the setup script in step 2, which
reads the REST `payload_schema`.

```bash
duckdb -unsigned demo/demo.duckdb \
  -cmd "LOAD 'build/debug/extension/qdrant/qdrant.duckdb_extension';" \
  -f demo/inspect.sql
```

## 5. Load the local mirror and build HNSW

```bash
duckdb -unsigned demo/demo.duckdb \
  -cmd "LOAD 'build/debug/extension/qdrant/qdrant.duckdb_extension';" \
  -f demo/local.sql
```

This reads the 460 MB parquet file over HTTPS, casts `vector` to `FLOAT[384]`,
and builds a cosine HNSW index. The cast matters: duck-vss accepts only
`FLOAT[N]`, and the metric must match `array_cosine_distance`.

The HNSW index is not buffer-managed. Budget a few hundred MB and a minute for
the build.

## 6. Run the Qdrant side

Load the extension in every CLI invocation. `-unsigned` is required. The
snippets below are POSIX shell; in PowerShell, put the `LOAD` inline in
`-cmd "LOAD '...'"`.

```bash
LOAD="LOAD 'build/debug/extension/qdrant/qdrant.duckdb_extension';"

duckdb -unsigned demo/demo.duckdb -cmd "$LOAD" -f out/topk.sql
duckdb -unsigned demo/demo.duckdb -cmd "$LOAD" -f out/text_topk.sql
duckdb -unsigned demo/demo.duckdb -cmd "$LOAD" -f out/hybrid.sql
```

`out/topk.sql` calls `qdrant_batch` once for all 50 query vectors:

```sql
SELECT q.query_id, b.id, b.score, b.payload
FROM qdrant_batch(
  collection := 'esci-products',
  queries := '[[0.1,...],[0.3,...]]',
  mode := 'dense',
  "using" := 'dense',
  "limit" := 10,
  payload_fields := 'product_id,title,brand'
) b
JOIN (VALUES (0, 114), (1, 2891)) AS q(query_index, query_id)
  ON q.query_index = b.query_index;
```

`out/text_topk.sql` does the same in text mode, with the BM25 knobs spelled out:

```sql
qdrant_batch(
  collection := 'esci-products',
  queries := '["cashew granola bars","protein bars"]',
  mode := 'text',
  field := 'text',
  k := 1.2,
  b := 0.75,
  "limit" := 10,
  payload_fields := 'product_id,title,brand'
)
```

`out/hybrid.sql` pairs each query vector with its text and asks Qdrant to fuse:

```sql
qdrant_hybrid_text(
  collection := 'esci-products',
  dense_query := [...],
  text_query := 'cashew granola bars',
  fusion := 'rrf',
  dense_using := 'dense',
  text_field := 'text',
  prefetch_limit := 100,
  "limit" := 10,
  payload_fields := 'product_id,title,brand'
)
```

Filters compose with all three. For example, BM25 for one color, where `color`
has a keyword payload index:

```sql
SELECT id, round(score, 4) AS score, payload->>'title' AS title
FROM qdrant_text(
  collection := 'esci-products',
  query := 'granola bars',
  field := 'text',
  k := 1.2,
  b := 0.75,
  filter := '{"must":[{"key":"color","match":{"value":"Green"}}]}',
  "limit" := 10,
  payload_fields := 'product_id,title,brand,color'
);
```

## 7. Exact scan in DuckDB

```bash
duckdb -unsigned demo/demo.duckdb -cmd "$LOAD" -f out/exact.sql
```

Fifty full scans of 164,900 x 384 vectors. This is the ground truth for the
recall number in the next step.

## 8. Fuse ranks and evaluate

```bash
duckdb -unsigned demo/demo.duckdb -cmd "$LOAD" -f demo/fuse.sql
duckdb -unsigned demo/demo.duckdb -cmd "$LOAD" -f demo/evaluate.sql
```

`demo/fuse.sql` builds RRF over the dense and BM25 runs entirely in SQL, as the
local cross-check. `demo/evaluate.sql` reports nDCG@10 for each run, including
the server-side `hybrid` run, and dense recall@10 against the exact scan.

Read the output like this:

- Compare `dense`, `bm25`, `hybrid`, and `rrf` nDCG. The snapshot's BM25 index
  and the dataset's embeddings are independent signals; fusion often wins, but
  the actual numbers depend on the query set, so report the run you measured.
- `hybrid` fuses on Qdrant with `prefetch_limit := 100`; `rrf` fuses the two
  top-10 lists in DuckDB. They are different candidate pools, so expect close
  but not identical numbers.
- Compare dense recall against exact. Anything below 1.0 is HNSW
  approximation. Raise `hnsw_ef_search` or the collection's HNSW `ef` to trade
  latency for recall.
- nDCG is computed only over judged products. A product returned without a
  judgment counts as irrelevant, which is the ESCI convention.

## 9. Local HNSW plan and latency

```bash
duckdb -unsigned demo/demo.duckdb \
  -cmd "LOAD vss; LOAD 'build/debug/extension/qdrant/qdrant.duckdb_extension';" \
  -f out/hnsw.sql
```

`EXPLAIN ANALYZE` should show `HNSW_INDEX_SCAN` for the literal query. If it
shows a sequential scan, check the literal cast (`::FLOAT[384]`, not
`::DOUBLE[]`) and the metric (`cosine` index with `array_cosine_distance`).

## 10. Readable Qdrant results

```bash
duckdb -unsigned demo/demo.duckdb -cmd "$LOAD" -f out/demo.sql
```

Dense, BM25, and server-side hybrid results side by side for three queries, with
titles and brands read from the payload in SQL.

## 11. Business join (Act 3)

```bash
duckdb -unsigned demo/demo.duckdb -cmd "$LOAD" -f demo/decide.sql
```

`demo/decide.sql` joins the server-side hybrid top-10 to two things:

- the real ESCI judgments in `out/judged.parquet`;
- a synthetic `synthetic_stock` table with `units` and `margin`, derived from a
  hash of `product_id`. It is reproducible and clearly **not** business data.

The rule is "in stock and at least 8 points of margin". The file prints the
candidate fate per query, one query before and after the rule, and nDCG@10 for
the 50-query page before and after. In the measured run, 135 of 500 candidates
were dropped and nDCG@10 fell from 0.2962 to 0.232: the filter is a business
decision with a quality cost, and the report shows both numbers.

## 12. Boundary: facets and formula queries (Act 5)

```bash
python demo/boundary.py
duckdb -unsigned demo/demo.duckdb -f demo/groupby.sql
```

Facet counts and formula/boost expressions stay in Qdrant; the extension does
not expose them. `demo/boundary.py` calls both over REST:

- `POST /collections/esci-products/facet` for `brand` and `color`;
- `POST /collections/esci-products/points/query` with a dense prefetch and
  `$score + 0.5 * match(brand = 'Nature Valley')`.

`demo/groupby.sql` is the DuckDB cross-check over the local `products` table.
Both sides count the same rows; the measured top values match exactly:

```text
brand:  Nike=992, adidas=754, Hanes=513, Amazon Essentials=460, Under Armour=455
color:  Black=18594, White=8114, Blue=3259, Red=2351, Silver=2336
```

That is the boundary in one place: Qdrant owns facets and score formulas,
DuckDB owns `GROUP BY` over data you already have.

## 13. One static report

```bash
configure/venv/Scripts/python.exe demo/report.py
# or: uv run --with duckdb==2.0.1 demo/report.py --out out/report.md
```

`demo/report.py` runs `demo/decide.sql`, `demo/fuse.sql`, and `demo/evaluate.sql`
against `demo/demo.duckdb`, reads the tables they create, and writes
`out/report.md`. It calls `qdrant_collection_info` for the header. No notebook
state and no hidden steps.

## 14. Smoke test

```bash
duckdb -unsigned -cmd "LOAD 'build/debug/extension/qdrant/qdrant.duckdb_extension'; SET qdrant_url='http://127.0.0.1:6334';" -f demo/smoke.sql
```

`demo/smoke.sql` binds and runs all three new functions, including fused paging
(`"limit" := 150` returned 150 distinct ids in the measured run).
`demo/limit-error.sql` is the expected failure: a batch limit of 130 must print
`limit 130 is above 128; qdrant_batch returns one page per query in v1`.

## Measured on Qdrant 1.20.2

Frozen run from 2026-11-18 on Qdrant 1.20.2 and DuckDB 2.0.0; not re-measured on the current Qdrant 1.20.4 / DuckDB 2.0.1 target.

Fifty judged ESCI queries, snapshot `esci-products.snapshot` (164,900 points),
DuckDB 2.0.0, extension built from this tree:

| Run | nDCG@10 |
| --- | --- |
| hybrid (`qdrant_hybrid_text`, RRF, prefetch 100) | 0.2962 |
| BM25 (`qdrant_batch` text mode) | 0.2858 |
| RRF in DuckDB over two top-10 lists | 0.2846 |
| dense (`qdrant_batch` dense mode) | 0.2396 |

Dense recall@10 against the exact DuckDB scan: 0.868. The synthetic business
rule in Act 3 keeps 365 of 500 candidates and moves nDCG@10 to 0.232.

These numbers are a frozen snapshot of one run, not a live query. Date, machine,
Qdrant version, and extension commit are in
[`measured-results.md`](measured-results.md).

The same 50 dense queries, same limit and payload fields, as one `qdrant_batch`
call and as 50 separate `qdrant_query` calls, returned identical
`(query_id, id, score)` rows: 0 differences. That is one RPC against 50 RPCs,
not a benchmark, and the demo does not time it.

Check that claim with a fresh in-memory database:

```bash
python demo/batch_parity.py
# or: uv run --with duckdb==2.0.1 demo/batch_parity.py --limit 50
```

`demo/batch_parity.py` needs `out/queries.parquet` from step 3, the built
extension, and Qdrant. It repeats the one-RPC and 50-call runs, then prints the
row and query counts, the `EXCEPT` count in both directions, and the
score-difference count. It never opens `demo/demo.duckdb`.

## What this demonstrates

1. A published Qdrant snapshot restores into Qdrant 1.20+ (measured on 1.20.2) and is immediately
   queryable through the extension with the model that built it.
2. Dense ANN, 1.20 BM25, and server-side dense+text fusion are all reachable
   from SQL, and ranks can also be fused where the data already is.
3. One `qdrant_batch` RPC answers many queries; DuckDB joins `query_index` back
   to its own query table.
4. DuckDB is the honest evaluator: exact distance, nDCG, recall, and joins
   with judgments, without a second pipeline.
5. The same rows and model work in duck-vss, so the local/offline path is not a
   different index with different behavior.
6. A business rule can be evaluated in SQL next to real judgments: candidates
   drop, ranks shift, and the quality cost is measured, with the synthetic table
   labeled as such.
7. Facets and score formulas stay in Qdrant; DuckDB `GROUP BY` is the cross-check
   and matches the server counts.
8. The remaining gaps are concrete: vectors out of Qdrant, deep batch pages
   above 128 per query, and the H&M catalog act. See
   [`docs/real-world.md`](../docs/real-world.md#roadmap).

## Limits

- Fifty queries is a demo, not a benchmark. Raise `--limit` for a real sweep.
  `qdrant_batch` removes the per-query RPC, but `limit` is still one page of at
  most 128 rows per query.
- The exact scan is only practical at this corpus size. At 10M x 1024, sample.
- Snapshot recovery requires a server that accepts the snapshot's format. The
  published ESCI snapshot requires 1.20+, which matches this demo.
- `synthetic_stock.units` and `synthetic_stock.margin` are hashed values, not
  inventory or margin data. Replace the table with real data to interpret the
  Act 3 result; the SQL shape stays the same.
- The H&M act (`Qdrant/hm_ecommerce_products`, BGE + SPLADE, facets, images) is
  not in this demo. It needs a reproducible ingest and query model first; it is
  a follow-up, not a blocker.

## Cleanup

```bash
docker compose -f demo/compose.yaml down -v
rm -rf demo/qdrant_storage demo/demo.duckdb demo/demo.duckdb.wal out
```

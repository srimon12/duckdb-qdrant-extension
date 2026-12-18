# Frozen demo results

This is a snapshot of one measured run, not a live query. Re-run
`demo/report.py` to produce current numbers. The run below used Qdrant 1.20.2
and DuckDB 2.0.0; the current supported baseline is Qdrant 1.20.4 and DuckDB
2.0.1, and the measurements have not been repeated on the patch releases.

Provenance:

- Date: 2026-11-18 10:04 UTC
- Machine: Windows 11 Pro (10.0.26300), Docker Desktop with the WSL2 backend
- Qdrant: `qdrant/qdrant:v1.20.2`
- DuckDB: v2.0.0 CLI
- Extension commit: `ae173be` on `feat/1.20.2-batch-hybrid-demo`
- Corpus: ESCI snapshot `esci-products.snapshot`, 164,900 points
- Queries: the first 50 judged ESCI queries from `demo/embed.py`

Measured nDCG@10:

| Run | nDCG@10 |
| --- | --- |
| hybrid (`qdrant_hybrid_text`, RRF, prefetch 100) | 0.2962 |
| BM25 (`qdrant_batch` text mode) | 0.2858 |
| RRF in DuckDB over two top-10 lists | 0.2846 |
| dense (`qdrant_batch` dense mode) | 0.2396 |

Dense recall@10 against the exact DuckDB scan: 0.868.

Business filter (judgments real, stock and margin synthetic): 500 candidates,
365 kept, 135 dropped; nDCG@10 0.2962 before and 0.232 after.

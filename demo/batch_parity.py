#!/usr/bin/env python3
"""Regenerate the batch-vs-single parity comparison on a fresh database.

Sends every query vector in one qdrant_batch RPC, then sends the same vectors
one qdrant_query call at a time with the same limit and payload fields. Both
result sets land in a new in-memory DuckDB database, so demo/demo.duckdb and any
earlier run are never read.

Prints the row and query counts, the EXCEPT count in both directions, and the
score-difference count. Exits non-zero if the two sides differ.

Prerequisites: Qdrant with the demo collection, the built extension, and
out/queries.parquet from demo/embed.py.

Run:
    python demo/batch_parity.py
    # or: uv run --with duckdb==2.0.0 demo/batch_parity.py --limit 50
"""

import argparse
import json
import pathlib

import duckdb

EXTENSION = "build/debug/extension/qdrant/qdrant.duckdb_extension"
PAYLOAD_FIELDS = "product_id,title,brand"


def sql_text(value):
    return "'" + value.replace("'", "''") + "'"


def vector_literal(values):
    return "[" + ",".join(repr(float(value)) for value in values) + "]"


def read_queries(con, path, limit):
    rows = con.execute(
        f"SELECT query_id, embedding FROM read_parquet({sql_text(str(path))})"
    ).fetchall()
    rows = rows[:limit]
    if not rows:
        raise SystemExit(f"no query vectors in {path}; run demo/embed.py first")
    return [(int(query_id), list(embedding)) for query_id, embedding in rows]


def run_batch(con, rows, collection, limit):
    batch = json.dumps(
        [[float(value) for value in embedding] for _, embedding in rows],
        separators=(",", ":"),
    )
    values = ", ".join(
        f"({index}, {query_id})" for index, (query_id, _) in enumerate(rows)
    )
    con.execute(
        "CREATE OR REPLACE TABLE batched "
        "(query_id BIGINT, id VARCHAR, score DOUBLE)"
    )
    con.execute(
        "INSERT INTO batched "
        "SELECT q.query_id, b.id, b.score "
        f"FROM qdrant_batch(collection := {sql_text(collection)}, "
        f"queries := {sql_text(batch)}, mode := 'dense', "
        f"\"using\" := 'dense', \"limit\" := {limit}, "
        f"payload_fields := {sql_text(PAYLOAD_FIELDS)}) b "
        f"JOIN (VALUES {values}) AS q(query_index, query_id) "
        "ON q.query_index = b.query_index"
    )


def run_singles(con, rows, collection, limit):
    con.execute(
        "CREATE OR REPLACE TABLE singles "
        "(query_id BIGINT, id VARCHAR, score DOUBLE)"
    )
    for query_id, embedding in rows:
        con.execute(
            "INSERT INTO singles "
            f"SELECT {query_id}, id, score "
            f"FROM qdrant_query(collection := {sql_text(collection)}, "
            f"query := {vector_literal(embedding)}, "
            f"\"using\" := 'dense', \"limit\" := {limit}, "
            f"payload_fields := {sql_text(PAYLOAD_FIELDS)})"
        )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--queries",
        type=pathlib.Path,
        default=pathlib.Path("out/queries.parquet"),
        help="query vectors from demo/embed.py",
    )
    parser.add_argument(
        "--extension",
        default=EXTENSION,
        help="built qdrant extension",
    )
    parser.add_argument(
        "--url", default="http://127.0.0.1:6334", help="Qdrant gRPC URL"
    )
    parser.add_argument("--collection", default="esci-products")
    parser.add_argument("--limit", type=int, default=50, help="number of queries")
    parser.add_argument("--top", type=int, default=10, help="rows per query")
    args = parser.parse_args()

    con = duckdb.connect(":memory:", config={"allow_unsigned_extensions": "true"})
    con.execute(f"LOAD {sql_text(args.extension)}")
    con.execute(f"SET qdrant_url = {sql_text(args.url)}")

    rows = read_queries(con, args.queries, args.limit)
    run_batch(con, rows, args.collection, args.top)
    run_singles(con, rows, args.collection, args.top)

    summary = con.execute(
        """
        WITH batch_only AS (
            SELECT query_id, id, score FROM batched
            EXCEPT
            SELECT query_id, id, score FROM singles
        ), single_only AS (
            SELECT query_id, id, score FROM singles
            EXCEPT
            SELECT query_id, id, score FROM batched
        )
        SELECT
            (SELECT count(*) FROM batched),
            (SELECT count(DISTINCT query_id) FROM batched),
            (SELECT count(*) FROM singles),
            (SELECT count(DISTINCT query_id) FROM singles),
            (SELECT count(*) FROM batch_only),
            (SELECT count(*) FROM single_only),
            (SELECT count(*) FROM batched b JOIN singles s USING (query_id, id)
                WHERE b.score <> s.score),
            (SELECT coalesce(max(abs(b.score - s.score)), 0)
                FROM batched b JOIN singles s USING (query_id, id))
        """
    ).fetchone()

    batch_rows, batch_queries, single_rows, single_queries = summary[:4]
    batch_only, single_only, score_diff, max_diff = summary[4:]

    print(f"queries compared: {len(rows)}")
    print(f"batched: {batch_rows} rows, {batch_queries} queries")
    print(f"singles: {single_rows} rows, {single_queries} queries")
    print(f"batched EXCEPT singles: {batch_only}")
    print(f"singles EXCEPT batched: {single_only}")
    print(f"score differences on matching (query_id, id): {score_diff}")
    print(f"max absolute score difference: {max_diff}")

    if any((batch_only, single_only, score_diff)):
        raise SystemExit("batch and single results differ")


if __name__ == "__main__":
    main()

//! `qdrant_text`: BM25 over a payload field's full-text index, from Qdrant 1.20.
//!
//! The field must have a text index with `scoring` enabled. The query is plain
//! text; Qdrant tokenizes it with the index settings. No vector is involved.

use std::sync::Mutex;

use duckdb_neo::{
    Result,
    bind_arguments::BindArguments,
    connection::Context,
    data_chunk::DataChunk,
    error::Error,
    extension::Extension,
    signature::{FunctionDocumentationBuilder, FunctionParameter, SignatureBuilder},
    table_function::{
        BindFunctionHandle, ExecColumnInfo, InitColumnData, TableFunctionBuilder,
        TableFunctionCallbacks,
    },
};

use crate::CATEGORY;
use crate::args::{
    bm25_weight, failure, invalid, optional_hnsw_ef, optional_string, positive_limit,
    required_string, score_threshold, validate_bm25,
};
use crate::emit::{Fetched, declare_scored, write_scored};
use crate::run::run_pages;
use crate::settings::{endpoint, with_payload};
use crate::types::{
    DEFAULT_LIMIT, Scope, TextRequest, parse_payload_fields, parse_scope_filter, text_page,
};

struct TextTable;

impl TableFunctionCallbacks for TextTable {
    type GlobalState = Mutex<Fetched<crate::result::QueryRow>>;
    type LocalState = ();
    type BindData = TextRequest;

    fn init_global_state(
        &self,
        _context: &Context,
        _bind_data: &Self::BindData,
        _column_data: InitColumnData<'_>,
    ) -> Result<Option<Self::GlobalState>> {
        Ok(Some(Mutex::new(Fetched::new())))
    }

    fn bind(
        &self,
        context: &Context,
        arguments: BindArguments<'_>,
        bind_handle: BindFunctionHandle<'_>,
    ) -> Result<Self::BindData> {
        declare_scored(context, bind_handle)?;
        let collection = required_string(&arguments, 0, "collection")?;
        let text = required_string(&arguments, 1, "query")?;
        let field_text = optional_string(&arguments, 2)?;
        let field = if field_text.is_empty() {
            "text".to_string()
        } else {
            field_text
        };
        let k = bm25_weight(&arguments, 10)?;
        let b = bm25_weight(&arguments, 11)?;
        validate_bm25(k, b)?;
        let request = TextRequest {
            scope: Scope {
                collection,
                limit: positive_limit(&arguments, 3, DEFAULT_LIMIT as i64)?,
                filter: parse_scope_filter(
                    &optional_string(&arguments, 4)?,
                    &optional_string(&arguments, 12)?,
                )
                .map_err(invalid)?,
                // A text query names the payload field in `using`.
                using: Some(field),
                score_threshold: score_threshold(&arguments, 5)?,
                with_payload: with_payload(context)?,
                payload_fields: parse_payload_fields(&optional_string(&arguments, 6)?)
                    .map_err(invalid)?,
                hnsw_ef: optional_hnsw_ef(&arguments, 13)?,
                endpoint: endpoint(
                    context,
                    &optional_string(&arguments, 7)?,
                    &optional_string(&arguments, 8)?,
                    match crate::args::optional_i64(&arguments, 9)? {
                        Some(0) => None,
                        other => other,
                    },
                )?,
            },
            text,
            k,
            b,
        };
        crate::client::enforce_budget(&request.scope.endpoint, request.scope.limit)
            .map_err(invalid)?;
        Ok(request)
    }

    fn exec(
        &self,
        _context: &Context,
        bind_data: &Self::BindData,
        _local_state: Option<&mut Self::LocalState>,
        global_state: Option<&Self::GlobalState>,
        output: &mut DataChunk<'_>,
        _column_info: ExecColumnInfo<'_>,
    ) -> Result<()> {
        let state =
            global_state.ok_or_else(|| Error::internal("qdrant_text: missing global state"))?;
        let mut scan = state
            .lock()
            .map_err(|_| Error::internal("qdrant_text: scan lock poisoned"))?;
        scan.load(|| run_text(bind_data).map_err(failure))?;
        let capacity = output.capacity()?;
        let (start, end) = scan.window(capacity);
        write_scored(output, &scan.rows, start, end - start)?;
        scan.next = end;
        Ok(())
    }
}

pub fn run_text(
    request: &TextRequest,
) -> std::result::Result<Vec<crate::result::QueryRow>, String> {
    let request = request.clone();
    run_pages(&request.scope, "qdrant_text", |offset, page| {
        text_page(&request, offset, page)
    })
}

pub fn register(extension: &Extension) -> Result<()> {
    TableFunctionBuilder::new(
        "qdrant_text",
        SignatureBuilder::new()
            .param(FunctionParameter::new::<String>("collection"))
            .param(FunctionParameter::new::<String>("query"))
            .param(FunctionParameter::with_default("field", "text".to_string()))
            .param(FunctionParameter::with_default("limit", DEFAULT_LIMIT as i64))
            .param(FunctionParameter::with_default("filter", String::new()))
            .param(FunctionParameter::with_default("score_threshold", f64::NAN))
            .param(FunctionParameter::with_default("payload_fields", String::new()))
            .param(FunctionParameter::with_default("url", String::new()))
            .param(FunctionParameter::with_default("api_key", String::new()))
            .param(FunctionParameter::with_default("timeout_secs", 0_i64))
            .param(FunctionParameter::with_default("k", 1.2_f64))
            .param(FunctionParameter::with_default("b", 0.75_f64))
            .param(FunctionParameter::with_default("filter_sql", String::new()))
            .param(FunctionParameter::with_default("hnsw_ef", 0_i64))
            .documentation(
                FunctionDocumentationBuilder::new()
                    .description(
                        "BM25 text search over a payload field indexed with scoring. Qdrant 1.20 and later. Returns id, score, and payload JSON.",
                    )
                    .add_example(
                        "BM25 products",
                        "SELECT * FROM qdrant_text(collection := 'articles', query := 'cashew granola bars', field := 'text', \"limit\" := 10)",
                    )
                    .add_example(
                        "Tuned BM25",
                        "SELECT * FROM qdrant_text(collection := 'articles', query := 'granola', k := 1.5, b := 0.5)",
                    )
                    .add_category(CATEGORY),
            ),
        TextTable,
    )
    .register(extension)
}

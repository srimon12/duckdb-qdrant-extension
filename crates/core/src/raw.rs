//! `qdrant_raw_query`: a checked JSON form of the Qdrant query request.
//!
//! Only documented request fields are accepted. Unknown keys, bad types, and
//! out-of-budget limits are errors, so a raw request cannot bypass validation.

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
use qdrant_client::qdrant::{Query, QueryPoints, QueryPointsBuilder, SearchParamsBuilder};
use serde_json::Value;

use crate::CATEGORY;
use crate::args::{failure, invalid, optional_string, required_string};
use crate::client::{check_deadline, client, deadline, enforce_budget, retry};
use crate::emit::{Fetched, declare_scored, write_scored};
use crate::error::context;
use crate::result::{QueryRow, scored_rows};
use crate::settings::endpoint;
use crate::types::{
    PAGE_SIZE, Scope, parse_payload_fields, parse_scope_filter, payload_selector, text_query,
};

#[derive(Clone)]
struct RawBind {
    collection: String,
    request: RawRequest,
    endpoint: crate::client::Endpoint,
}

#[derive(Clone)]
struct RawRequest {
    query: Query,
    using: Option<String>,
    filter: Option<qdrant_client::qdrant::Filter>,
    limit: u64,
    offset: Option<u64>,
    score_threshold: Option<f32>,
    hnsw_ef: Option<u64>,
    exact: Option<bool>,
    indexed_only: Option<bool>,
    with_payload: bool,
    payload_fields: Option<Vec<String>>,
}

struct RawTable;

impl TableFunctionCallbacks for RawTable {
    type GlobalState = Mutex<Fetched<QueryRow>>;
    type LocalState = ();
    type BindData = RawBind;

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
        let request =
            parse_request(&required_string(&arguments, 1, "request")?).map_err(invalid)?;
        let endpoint = endpoint(
            context,
            &optional_string(&arguments, 2)?,
            &optional_string(&arguments, 3)?,
            match crate::args::optional_i64(&arguments, 4)? {
                Some(0) => None,
                other => other,
            },
        )?;
        enforce_budget(&endpoint, request.limit).map_err(invalid)?;
        Ok(RawBind {
            collection,
            request,
            endpoint,
        })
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
        let state = global_state
            .ok_or_else(|| Error::internal("qdrant_raw_query: missing global state"))?;
        let mut scan = state
            .lock()
            .map_err(|_| Error::internal("qdrant_raw_query: scan lock poisoned"))?;
        scan.load(|| run_raw(bind_data).map_err(failure))?;
        let capacity = output.capacity()?;
        let (start, end) = scan.window(capacity);
        write_scored(output, &scan.rows, start, end - start)?;
        scan.next = end;
        Ok(())
    }
}

fn parse_request(text: &str) -> std::result::Result<RawRequest, String> {
    let value: Value =
        serde_json::from_str(text).map_err(|err| format!("invalid raw request JSON: {err}"))?;
    let object = value
        .as_object()
        .ok_or_else(|| "raw request must be a JSON object".to_string())?;
    for key in object.keys() {
        if !matches!(
            key.as_str(),
            "query"
                | "using"
                | "filter"
                | "filter_sql"
                | "limit"
                | "offset"
                | "score_threshold"
                | "hnsw_ef"
                | "params"
                | "with_payload"
                | "payload_fields"
        ) {
            return Err(format!("unsupported raw request field {key}"));
        }
    }
    let query_value = object
        .get("query")
        .ok_or_else(|| "raw request needs query".to_string())?;
    let query = parse_query(query_value)?;
    let using = match object.get("using") {
        None => None,
        Some(Value::String(text)) if !text.trim().is_empty() => Some(text.clone()),
        Some(_) => return Err("using must be a non-empty string".to_string()),
    };
    let filter_json = object
        .get("filter")
        .map(Value::to_string)
        .unwrap_or_default();
    let filter_sql = match object.get("filter_sql") {
        None => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(_) => return Err("filter_sql must be a string".to_string()),
    };
    let filter = parse_scope_filter(&filter_json, &filter_sql)?;
    let limit = match object.get("limit") {
        None => 10,
        Some(value) => value
            .as_u64()
            .filter(|limit| *limit > 0)
            .ok_or_else(|| "limit must be a positive integer".to_string())?,
    };
    if limit > PAGE_SIZE {
        return Err(format!(
            "raw query limit {limit} is above {PAGE_SIZE}; qdrant_raw_query returns one page"
        ));
    }
    let offset = match object.get("offset") {
        None => None,
        Some(value) => Some(
            value
                .as_u64()
                .ok_or_else(|| "offset must be a non-negative integer".to_string())?,
        ),
    };
    let score_threshold = match object.get("score_threshold") {
        None | Some(Value::Null) => None,
        Some(value) => {
            let number = value
                .as_f64()
                .ok_or_else(|| "score_threshold must be a number".to_string())?;
            if !number.is_finite() {
                return Err("score_threshold must be finite".to_string());
            }
            let threshold = number as f32;
            if !threshold.is_finite() {
                return Err("score_threshold is out of range for f32".to_string());
            }
            Some(threshold)
        }
    };
    let mut hnsw_ef = match object.get("hnsw_ef") {
        None | Some(Value::Null) => None,
        Some(value) => Some(parse_positive_u64(value, "hnsw_ef")?),
    };
    let mut exact = None;
    let mut indexed_only = None;
    if let Some(params) = object.get("params") {
        let params = params
            .as_object()
            .ok_or_else(|| "params must be a JSON object".to_string())?;
        for key in params.keys() {
            if !matches!(key.as_str(), "hnsw_ef" | "exact" | "indexed_only") {
                return Err(format!("unsupported params field {key}"));
            }
        }
        if let Some(value) = params.get("hnsw_ef") {
            let from_params = parse_positive_u64(value, "params.hnsw_ef")?;
            if hnsw_ef.is_some() {
                return Err("hnsw_ef appears both at top level and in params".to_string());
            }
            hnsw_ef = Some(from_params);
        }
        if let Some(value) = params.get("exact") {
            exact = Some(
                value
                    .as_bool()
                    .ok_or_else(|| "params.exact must be a boolean".to_string())?,
            );
        }
        if let Some(value) = params.get("indexed_only") {
            indexed_only = Some(
                value
                    .as_bool()
                    .ok_or_else(|| "params.indexed_only must be a boolean".to_string())?,
            );
        }
    }
    let (with_payload, payload_fields) = if let Some(value) = object.get("with_payload") {
        let flag = value
            .as_bool()
            .ok_or_else(|| "with_payload must be a boolean".to_string())?;
        if object.contains_key("payload_fields") {
            return Err("pass with_payload or payload_fields, not both".to_string());
        }
        (flag, None)
    } else if let Some(value) = object.get("payload_fields") {
        let fields = match value {
            Value::String(text) => parse_payload_fields(text)?,
            Value::Array(items) => Some(
                items
                    .iter()
                    .map(|item| {
                        let field = item
                            .as_str()
                            .ok_or_else(|| "payload_fields entries must be strings".to_string())?;
                        if field.trim().is_empty() {
                            return Err(
                                "payload_fields entries must be non-empty strings".to_string()
                            );
                        }
                        Ok(field.to_string())
                    })
                    .collect::<std::result::Result<Vec<_>, String>>()?,
            ),
            _ => return Err("payload_fields must be a string or string array".to_string()),
        };
        (true, fields)
    } else {
        (true, None)
    };
    Ok(RawRequest {
        query,
        using,
        filter,
        limit,
        offset,
        score_threshold,
        hnsw_ef,
        exact,
        indexed_only,
        with_payload,
        payload_fields,
    })
}

fn parse_positive_u64(value: &Value, name: &str) -> std::result::Result<u64, String> {
    let number = value
        .as_u64()
        .filter(|number| *number > 0)
        .ok_or_else(|| format!("{name} must be a positive integer"))?;
    Ok(number)
}

fn parse_query(value: &Value) -> std::result::Result<Query, String> {
    match value {
        Value::Array(items) => {
            let mut vector = Vec::with_capacity(items.len());
            for (index, item) in items.iter().enumerate() {
                let number = item
                    .as_f64()
                    .ok_or_else(|| format!("query vector item {index} is not a number"))?;
                let value = number as f32;
                if !number.is_finite() || !value.is_finite() {
                    return Err(format!("query vector item {index} is not finite"));
                }
                vector.push(value);
            }
            if vector.is_empty() {
                return Err("query vector is empty".to_string());
            }
            Ok(Query::new_nearest(vector))
        }
        Value::String(text) if !text.trim().is_empty() => Ok(text_query(text, None, None)),
        Value::Object(object) => {
            if let Some(Value::String(text)) = object.get("text") {
                if text.trim().is_empty() {
                    return Err("query.text is empty".to_string());
                }
                for key in object.keys() {
                    if !matches!(key.as_str(), "text" | "k" | "b") {
                        return Err(format!("unsupported query object field {key}"));
                    }
                }
                let k = optional_weight(object.get("k"), "query.k")?;
                let b = optional_weight(object.get("b"), "query.b")?;
                if let Some(k) = k
                    && k < 0.0
                {
                    return Err("query.k must be zero or greater".to_string());
                }
                if let Some(b) = b
                    && !(0.0..=1.0).contains(&b)
                {
                    return Err("query.b must be between 0 and 1".to_string());
                }
                return Ok(text_query(text, k, b));
            }
            Err("query object must contain text or be a vector array".to_string())
        }
        _ => Err("query must be a vector array, string, or {text, k, b} object".to_string()),
    }
}

fn optional_weight(value: Option<&Value>, name: &str) -> std::result::Result<Option<f32>, String> {
    let Some(value) = value else {
        return Ok(None);
    };
    let number = value
        .as_f64()
        .ok_or_else(|| format!("{name} must be a number"))?;
    if !number.is_finite() {
        return Err(format!("{name} must be finite"));
    }
    let weight = number as f32;
    if !weight.is_finite() {
        return Err(format!("{name} is out of range for f32"));
    }
    Ok((weight != 0.0).then_some(weight))
}

/// Parse and run one checked raw request. Used by the live tests.
#[cfg(test)]
pub(crate) fn run_raw_query(
    collection: &str,
    request_text: &str,
    endpoint: &crate::client::Endpoint,
) -> std::result::Result<Vec<QueryRow>, String> {
    let request = parse_request(request_text)?;
    run_raw(&RawBind {
        collection: collection.to_string(),
        request,
        endpoint: endpoint.clone(),
    })
}

fn run_raw(bind: &RawBind) -> std::result::Result<Vec<QueryRow>, String> {
    let request = &bind.request;
    let scope = Scope {
        collection: bind.collection.clone(),
        limit: request.limit,
        filter: None,
        using: None,
        score_threshold: None,
        with_payload: request.with_payload,
        payload_fields: None,
        hnsw_ef: None,
        endpoint: bind.endpoint.clone(),
    };
    enforce_budget(&scope.endpoint, request.limit)?;
    let deadline_at = deadline(&scope.endpoint);
    check_deadline(deadline_at)?;
    let mut query = QueryPointsBuilder::new(bind.collection.clone())
        .query(request.query.clone())
        .limit(request.limit)
        .with_payload(payload_selector(
            request.with_payload,
            request.payload_fields.as_deref(),
        ));
    if let Some(using) = &request.using {
        query = query.using(using.clone());
    }
    if let Some(filter) = &request.filter {
        query = query.filter(filter.clone());
    }
    if let Some(offset) = request.offset {
        query = query.offset(offset);
    }
    if let Some(threshold) = request.score_threshold {
        query = query.score_threshold(threshold);
    }
    if request.hnsw_ef.is_some() || request.exact.is_some() || request.indexed_only.is_some() {
        let mut params = SearchParamsBuilder::default();
        if let Some(ef) = request.hnsw_ef {
            params = params.hnsw_ef(ef);
        }
        if let Some(exact) = request.exact {
            params = params.exact(exact);
        }
        if let Some(indexed_only) = request.indexed_only {
            params = params.indexed_only(indexed_only);
        }
        query = query.params(params.build());
    }
    let built: QueryPoints = query.build();
    let qdrant = client(&scope.endpoint)?;
    let response = retry(deadline_at, scope.endpoint.max_concurrent_calls, || {
        let qdrant = qdrant.clone();
        let built = built.clone();
        async move { qdrant.query(built).await }
    })
    .map_err(|err| context("qdrant_raw_query", &bind.collection, err))?;
    check_deadline(deadline_at)?;
    scored_rows(response.result).map_err(|err| context("qdrant_raw_query", &bind.collection, err))
}

pub fn register(extension: &Extension) -> Result<()> {
    TableFunctionBuilder::new(
        "qdrant_raw_query",
        SignatureBuilder::new()
            .param(FunctionParameter::new::<String>("collection"))
            .param(FunctionParameter::new::<String>("request"))
            .param(FunctionParameter::with_default("url", String::new()))
            .param(FunctionParameter::with_default("api_key", String::new()))
            .param(FunctionParameter::with_default("timeout_secs", 0_i64))
            .documentation(
                FunctionDocumentationBuilder::new()
                    .description(
                        "Checked raw Qdrant query JSON. Accepts query (vector, text, or {text,k,b}), using, filter or filter_sql, limit <= 128, offset, score_threshold, hnsw_ef, params ({exact, indexed_only, hnsw_ef}), with_payload, and payload_fields. Returns id, score, and payload JSON.",
                    )
                    .add_example(
                        "Raw request with HNSW beam",
                        "SELECT * FROM qdrant_raw_query(collection := 'articles', request := '{\"query\":[0.1,0.2],\"limit\":5,\"params\":{\"hnsw_ef\":128,\"exact\":true}}')",
                    )
                    .add_category(CATEGORY),
            ),
        RawTable,
    )
    .register(extension)
}

#[cfg(test)]
mod tests {
    use super::*;
    use qdrant_client::qdrant::query;

    #[test]
    fn parses_checked_raw_request() {
        let request = parse_request(
            r#"{"query":[0.1,0.2],"limit":5,"filter_sql":"year >= 2024","params":{"hnsw_ef":128,"exact":true},"payload_fields":["title"]}"#,
        )
        .unwrap();
        assert_eq!(request.limit, 5);
        assert_eq!(request.hnsw_ef, Some(128));
        assert_eq!(request.exact, Some(true));
        assert!(matches!(
            request.query.variant,
            Some(query::Variant::Nearest(_))
        ));
        let request = parse_request(r#"{"query":{"text":"granola","k":1.5}}"#).unwrap();
        assert!(matches!(
            request.query.variant,
            Some(query::Variant::Text(_))
        ));
    }

    #[test]
    fn rejects_unknown_or_unsafe_raw_fields() {
        assert!(parse_request(r#"{"query":[1.0],"unknown":1}"#).is_err());
        assert!(parse_request(r#"{"query":[]}"#).is_err());
        assert!(parse_request(r#"{"query":[1.0],"limit":1000}"#).is_err());
        assert!(parse_request(r#"{"query":[1.0],"filter":{},"filter_sql":"year=1"}"#).is_err());
        assert!(parse_request(r#"{"query":[1.0],"params":{"hnsw_ef":1},"hnsw_ef":2}"#).is_err());
        assert!(parse_request(r#"{"query":[1.0],"lookup_from":{"collection":"x"}}"#).is_err());
        assert!(parse_request(r#"{"query":[1.0],"shard_key":"x"}"#).is_err());
        assert!(parse_request(r#"{"query":[1.0],"exact":true}"#).is_err());
        assert!(parse_request(r#"{"query":[1.0],"limit":0}"#).is_err());
        assert!(parse_request(r#"{"query":[1.0],"offset":-1}"#).is_err());
        assert!(parse_request(r#"{"query":[1.0],"params":{"hnsw_ef":0}}"#).is_err());
        assert!(parse_request(r#"{"query":[1.0],"params":{"unknown":true}}"#).is_err());
        assert!(
            parse_request(r#"{"query":[1.0],"with_payload":true,"payload_fields":"x"}"#).is_err()
        );
        assert!(parse_request(r#"{"query":[1.0],"payload_fields":[""]}"#).is_err());
        assert!(parse_request(r#"{"query":[1.0],"payload_fields":[1]}"#).is_err());
        assert!(parse_request(r#"{"query":[1.0],"score_threshold":1e300}"#).is_err());
        assert!(parse_request(r#"{"query":[1.0],"score_threshold":"x"}"#).is_err());
        assert!(parse_request(r#"{"query":{"text":"x","k":-1}}"#).is_err());
        assert!(parse_request(r#"{"query":{"text":"x","b":1.5}}"#).is_err());
        assert!(parse_request(r#"{"query":{"text":"x","k":1e300}}"#).is_err());
        assert!(parse_request(r#"{"query":[1e300]}"#).is_err());
        assert!(parse_request(r#"{"query":[1.0],"using":""}"#).is_err());
        assert!(parse_request(r#"{"query":[1.0],"params":{"exact":"yes"}}"#).is_err());
        assert!(parse_request(r#"{"query":[1.0],"params":{"indexed_only":1}}"#).is_err());
        assert!(parse_request(r#"{"query":[1.0],"filter":"not-an-object"}"#).is_err());
        assert!(parse_request(r#"{"query":[1.0],"filter_sql":"year = 1; DROP TABLE x"}"#).is_err());
    }

    #[test]
    fn parses_valid_raw_variants() {
        let request = parse_request(
            r#"{"query":"cashew","using":"body","limit":10,"offset":2,"score_threshold":0.5,"with_payload":false}"#,
        )
        .unwrap();
        assert_eq!(request.limit, 10);
        assert_eq!(request.offset, Some(2));
        assert!(!request.with_payload);
        assert!(matches!(
            request.query.variant,
            Some(query::Variant::Text(_))
        ));
        let request = parse_request(
            r#"{"query":[1.0],"params":{"indexed_only":true},"payload_fields":["title","year"]}"#,
        )
        .unwrap();
        assert_eq!(request.indexed_only, Some(true));
        assert_eq!(
            request.payload_fields,
            Some(vec!["title".to_string(), "year".to_string()])
        );
        let request = parse_request(
            r#"{"query":{"text":"granola","b":0.5},"filter":{"must":[]},"with_payload":true}"#,
        )
        .unwrap();
        assert_eq!(request.limit, 10);
    }
}

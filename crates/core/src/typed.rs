//! `qdrant_scan`: a typed payload table function for joins and aggregation.
//!
//! `fields` gives the payload schema, either as `name TYPE, ...` or a JSON
//! object. Columns are `_qdrant_id`, nullable `_qdrant_score`, then one typed
//! column per payload field. Projection pushdown narrows both output columns
//! and the payload fields requested from Qdrant.

use std::collections::HashSet;
use std::sync::Mutex;

use duckdb_neo::{
    DuckDBType, Result,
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
    types::List,
};
use serde_json::{Map, Value};

use crate::CATEGORY;
use crate::args::{
    failure, invalid, optional_hnsw_ef, optional_string, optional_vector, positive_limit,
    required_string, score_threshold,
};
use crate::client::enforce_budget;
use crate::run::run_pages;
use crate::scroll::{ScrollRequest, run_scroll};
use crate::settings::{endpoint, with_payload};
use crate::types::{QueryRequest, Scope, nearest_page, parse_scope_filter};

const DEFAULT_SCAN_LIMIT: i64 = 1000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FieldKind {
    String,
    BigInt,
    Double,
    Bool,
}

impl FieldKind {
    fn parse(text: &str) -> std::result::Result<Self, String> {
        match text.trim().to_ascii_uppercase().as_str() {
            "VARCHAR" | "TEXT" | "STRING" | "CHAR" => Ok(Self::String),
            "BIGINT" | "INTEGER" | "INT" | "LONG" => Ok(Self::BigInt),
            "DOUBLE" | "FLOAT" | "REAL" => Ok(Self::Double),
            "BOOLEAN" | "BOOL" => Ok(Self::Bool),
            other => Err(format!(
                "unsupported typed scan field type {other}; use VARCHAR, BIGINT, DOUBLE, or BOOLEAN"
            )),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct FieldSpec {
    pub(crate) name: String,
    pub(crate) kind: FieldKind,
}

pub(crate) fn parse_fields(text: &str) -> std::result::Result<Vec<FieldSpec>, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err(
            "fields is empty; pass payload fields, for example 'title VARCHAR, year BIGINT'"
                .to_string(),
        );
    }
    let entries: Vec<(String, String)> = if text.starts_with('{') {
        let value: Value =
            serde_json::from_str(text).map_err(|err| format!("invalid fields JSON: {err}"))?;
        let object = value
            .as_object()
            .ok_or_else(|| "fields JSON must be an object".to_string())?;
        object
            .iter()
            .map(|(name, kind)| {
                let kind = kind
                    .as_str()
                    .ok_or_else(|| format!("fields JSON type for {name} must be a string"))?;
                Ok((name.clone(), kind.to_string()))
            })
            .collect::<std::result::Result<Vec<_>, String>>()?
    } else {
        let mut entries = Vec::new();
        for entry in text.split(',') {
            let entry = entry.trim();
            if entry.is_empty() {
                continue;
            }
            let parts: Vec<&str> = entry.split_whitespace().collect();
            let [name, kind] = parts.as_slice() else {
                return Err(format!("field entry {entry:?} must be 'name TYPE'"));
            };
            entries.push(((*name).to_string(), (*kind).to_string()));
        }
        entries
    };
    if entries.is_empty() {
        return Err("fields is empty".to_string());
    }
    let mut seen = HashSet::new();
    let mut fields = Vec::with_capacity(entries.len());
    for (name, kind) in entries {
        validate_name(&name)?;
        if name.eq_ignore_ascii_case("_qdrant_id") || name.eq_ignore_ascii_case("_qdrant_score") {
            return Err(format!("field name {name} is reserved"));
        }
        if !seen.insert(name.to_ascii_lowercase()) {
            return Err(format!("field name {name} appears more than once"));
        }
        fields.push(FieldSpec {
            name,
            kind: FieldKind::parse(&kind)?,
        });
    }
    Ok(fields)
}

fn validate_name(name: &str) -> std::result::Result<(), String> {
    if name.is_empty() {
        return Err("field name is empty".to_string());
    }
    for segment in name.split('.') {
        let mut chars = segment.chars();
        let Some(first) = chars.next() else {
            return Err(format!("field name {name:?} has an empty path segment"));
        };
        if !(first.is_ascii_alphabetic() || first == '_')
            || !chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
        {
            return Err(format!(
                "field name {name:?} must use ASCII letters, digits, underscores, and dots between path segments"
            ));
        }
    }
    Ok(())
}

#[derive(Clone)]
pub(crate) struct TypedScanBind {
    pub(crate) fields: Vec<FieldSpec>,
    pub(crate) query: Option<Vec<f32>>,
    pub(crate) scope: Scope,
}

pub(crate) struct TypedRow {
    pub(crate) id: String,
    pub(crate) score: Option<f64>,
    pub(crate) payload: Map<String, Value>,
}

struct TypedState {
    rows: Vec<TypedRow>,
    next: usize,
    loaded: bool,
    projection: Vec<usize>,
}

impl TypedState {
    fn new() -> Self {
        Self {
            rows: Vec::new(),
            next: 0,
            loaded: false,
            projection: Vec::new(),
        }
    }
}

struct TypedScanTable;

impl TableFunctionCallbacks for TypedScanTable {
    type GlobalState = Mutex<TypedState>;
    type LocalState = ();
    type BindData = TypedScanBind;

    fn init_global_state(
        &self,
        _context: &Context,
        _bind_data: &Self::BindData,
        _column_data: InitColumnData<'_>,
    ) -> Result<Option<Self::GlobalState>> {
        Ok(Some(Mutex::new(TypedState::new())))
    }

    fn bind(
        &self,
        context: &Context,
        arguments: BindArguments<'_>,
        bind_handle: BindFunctionHandle<'_>,
    ) -> Result<Self::BindData> {
        let collection = required_string(&arguments, 0, "collection")?;
        let fields = parse_fields(&required_string(&arguments, 1, "fields")?).map_err(invalid)?;
        bind_handle.add_result_column("_qdrant_id", &String::logical_type(context)?)?;
        bind_handle.add_result_column("_qdrant_score", &f64::logical_type(context)?)?;
        for field in &fields {
            let logical = match field.kind {
                FieldKind::String => String::logical_type(context)?,
                FieldKind::BigInt => i64::logical_type(context)?,
                FieldKind::Double => f64::logical_type(context)?,
                FieldKind::Bool => bool::logical_type(context)?,
            };
            bind_handle.add_result_column(&field.name, &logical)?;
        }
        let query = optional_vector(&arguments, 2)?;
        let limit = positive_limit(&arguments, 3, DEFAULT_SCAN_LIMIT)?;
        let filter = parse_scope_filter(
            &optional_string(&arguments, 4)?,
            &optional_string(&arguments, 5)?,
        )
        .map_err(invalid)?;
        let using_text = optional_string(&arguments, 6)?;
        let using = (!using_text.is_empty()).then_some(using_text);
        let scope = Scope {
            collection,
            limit,
            filter,
            using,
            score_threshold: score_threshold(&arguments, 7)?,
            with_payload: with_payload(context)?,
            payload_fields: None,
            hnsw_ef: optional_hnsw_ef(&arguments, 8)?,
            endpoint: endpoint(
                context,
                &optional_string(&arguments, 9)?,
                &optional_string(&arguments, 10)?,
                match crate::args::optional_i64(&arguments, 11)? {
                    Some(0) => None,
                    other => other,
                },
            )?,
        };
        crate::client::enforce_budget(&scope.endpoint, scope.limit).map_err(invalid)?;
        if query.is_none()
            && (scope.using.is_some() || scope.score_threshold.is_some() || scope.hnsw_ef.is_some())
        {
            return Err(Error::invalid_input(
                "using, score_threshold, and hnsw_ef need a query vector in qdrant_scan",
            ));
        }
        Ok(TypedScanBind {
            fields,
            query,
            scope,
        })
    }

    fn exec(
        &self,
        _context: &Context,
        bind_data: &Self::BindData,
        _local_state: Option<&mut Self::LocalState>,
        global_state: Option<&Self::GlobalState>,
        output: &mut DataChunk<'_>,
        column_info: ExecColumnInfo<'_>,
    ) -> Result<()> {
        let state =
            global_state.ok_or_else(|| Error::internal("qdrant_scan: missing global state"))?;
        let mut scan = state
            .lock()
            .map_err(|_| Error::internal("qdrant_scan: scan lock poisoned"))?;
        if !scan.loaded {
            let projection = (0..column_info.count()?)
                .map(|index| column_info.get_column_index(index))
                .collect::<Result<Vec<_>>>()?;
            let mut payload_fields = Vec::new();
            for &declared in &projection {
                if declared >= 2 {
                    let name = bind_data
                        .fields
                        .get(declared - 2)
                        .ok_or_else(|| {
                            Error::internal("qdrant_scan: projected column out of range")
                        })?
                        .name
                        .clone();
                    if !payload_fields.contains(&name) {
                        payload_fields.push(name);
                    }
                }
            }
            scan.rows = run_typed(bind_data, &payload_fields).map_err(failure)?;
            scan.projection = projection;
            scan.loaded = true;
        }
        let capacity = output.capacity()?;
        let end = (scan.next + capacity).min(scan.rows.len());
        let count = end - scan.next;
        for (output_index, &declared) in scan.projection.iter().enumerate() {
            if declared == 0 {
                let mut column = output.get_vector_at_mut::<String>(output_index)?;
                column.set_size(count)?;
                let mut writer = column.writer()?;
                for row in 0..count {
                    writer.set(row, &scan.rows[scan.next + row].id)?;
                }
            } else if declared == 1 {
                let mut column = output.get_vector_at_mut::<f64>(output_index)?;
                column.set_size(count)?;
                let mut writer = column.writer()?;
                for row in 0..count {
                    let score = scan.rows[scan.next + row].score;
                    writer.set_option(row, score.as_ref())?;
                }
            } else {
                let field = bind_data
                    .fields
                    .get(declared - 2)
                    .ok_or_else(|| Error::internal("qdrant_scan: projected column out of range"))?;
                write_typed_column(output, output_index, &scan.rows[scan.next..end], field)?;
            }
        }
        scan.next = end;
        Ok(())
    }
}

fn payload_value<'a>(payload: &'a Map<String, Value>, path: &str) -> Option<&'a Value> {
    let mut segments = path.split('.');
    let mut current = payload.get(segments.next()?)?;
    for segment in segments {
        current = match current {
            Value::Object(object) => object.get(segment)?,
            _ => return None,
        };
    }
    Some(current)
}

fn write_typed_column(
    output: &mut DataChunk<'_>,
    output_index: usize,
    rows: &[TypedRow],
    field: &FieldSpec,
) -> Result<()> {
    match field.kind {
        FieldKind::String => {
            let mut column = output.get_vector_at_mut::<String>(output_index)?;
            column.set_size(rows.len())?;
            let mut writer = column.writer()?;
            let mut values = Vec::with_capacity(rows.len());
            for row in rows {
                values.push(payload_string(
                    payload_value(&row.payload, &field.name),
                    &field.name,
                )?);
            }
            for (index, value) in values.iter().enumerate() {
                writer.set_option(index, value.as_deref())?;
            }
        }
        FieldKind::BigInt => {
            let mut column = output.get_vector_at_mut::<i64>(output_index)?;
            column.set_size(rows.len())?;
            let mut writer = column.writer()?;
            let mut values = Vec::with_capacity(rows.len());
            for row in rows {
                values.push(payload_i64(
                    payload_value(&row.payload, &field.name),
                    &field.name,
                )?);
            }
            for (index, value) in values.iter().enumerate() {
                writer.set_option(index, value.as_ref())?;
            }
        }
        FieldKind::Double => {
            let mut column = output.get_vector_at_mut::<f64>(output_index)?;
            column.set_size(rows.len())?;
            let mut writer = column.writer()?;
            let mut values = Vec::with_capacity(rows.len());
            for row in rows {
                values.push(payload_f64(
                    payload_value(&row.payload, &field.name),
                    &field.name,
                )?);
            }
            for (index, value) in values.iter().enumerate() {
                writer.set_option(index, value.as_ref())?;
            }
        }
        FieldKind::Bool => {
            let mut column = output.get_vector_at_mut::<bool>(output_index)?;
            column.set_size(rows.len())?;
            let mut writer = column.writer()?;
            let mut values = Vec::with_capacity(rows.len());
            for row in rows {
                values.push(payload_bool(
                    payload_value(&row.payload, &field.name),
                    &field.name,
                )?);
            }
            for (index, value) in values.iter().enumerate() {
                writer.set_option(index, value.as_ref())?;
            }
        }
    }
    Ok(())
}

fn payload_string(value: Option<&Value>, field: &str) -> Result<Option<String>> {
    Ok(match value {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => Some(text.clone()),
        Some(Value::Number(number)) => Some(number.to_string()),
        Some(Value::Bool(flag)) => Some(flag.to_string()),
        Some(other) => Some(
            serde_json::to_string(other)
                .map_err(|err| Error::invalid_input(format!("payload field {field}: {err}")))?,
        ),
    })
}

fn payload_i64(value: Option<&Value>, field: &str) -> Result<Option<i64>> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(number)) => {
            if let Some(number) = number.as_i64() {
                return Ok(Some(number));
            }
            if let Some(number) = number.as_f64()
                && number.is_finite()
                && number.fract() == 0.0
                && (-9_223_372_036_854_775_808.0..9_223_372_036_854_775_808.0).contains(&number)
            {
                return Ok(Some(number as i64));
            }
            Err(Error::invalid_input(format!(
                "payload field {field} is not a BIGINT"
            )))
        }
        Some(other) => Err(Error::invalid_input(format!(
            "payload field {field} expected BIGINT, got {other}"
        ))),
    }
}

fn payload_f64(value: Option<&Value>, field: &str) -> Result<Option<f64>> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(number)) => {
            let number = number
                .as_f64()
                .filter(|number| number.is_finite())
                .ok_or_else(|| {
                    Error::invalid_input(format!("payload field {field} is not a finite DOUBLE"))
                })?;
            Ok(Some(number))
        }
        Some(other) => Err(Error::invalid_input(format!(
            "payload field {field} expected DOUBLE, got {other}"
        ))),
    }
}

fn payload_bool(value: Option<&Value>, field: &str) -> Result<Option<bool>> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(flag)) => Ok(Some(*flag)),
        Some(other) => Err(Error::invalid_input(format!(
            "payload field {field} expected BOOLEAN, got {other}"
        ))),
    }
}

pub(crate) fn run_typed(
    bind: &TypedScanBind,
    payload_fields: &[String],
) -> std::result::Result<Vec<TypedRow>, String> {
    let mut scope = bind.scope.clone();
    scope.payload_fields = Some(payload_fields.to_vec());
    enforce_budget(&scope.endpoint, scope.limit)?;
    if let Some(vector) = &bind.query {
        let request = QueryRequest {
            scope: scope.clone(),
            vector: vector.clone(),
        };
        let rows = run_pages(&request.scope, "qdrant_scan", |offset, page| {
            nearest_page(&request, offset, page)
        })?;
        rows.into_iter()
            .map(|row| {
                let payload = parse_payload_map(&row.payload)?;
                Ok(TypedRow {
                    id: row.id,
                    score: Some(row.score),
                    payload,
                })
            })
            .collect()
    } else {
        let rows = run_scroll(&ScrollRequest {
            scope,
            offset: None,
        })?;
        rows.into_iter()
            .map(|row| {
                let payload = parse_payload_map(&row.payload)?;
                Ok(TypedRow {
                    id: row.id,
                    score: None,
                    payload,
                })
            })
            .collect()
    }
}

fn parse_payload_map(text: &str) -> std::result::Result<Map<String, Value>, String> {
    let value: Value = serde_json::from_str(text).map_err(|err| format!("payload JSON: {err}"))?;
    match value {
        Value::Object(map) => Ok(map),
        _ => Err("payload JSON must be an object".to_string()),
    }
}

pub fn register(extension: &Extension) -> Result<()> {
    TableFunctionBuilder::new(
        "qdrant_scan",
        SignatureBuilder::new()
            .param(FunctionParameter::new::<String>("collection"))
            .param(FunctionParameter::new::<String>("fields"))
            .param(FunctionParameter::with_default(
                "query",
                List(Vec::<Option<f64>>::new()),
            ))
            .param(FunctionParameter::with_default(
                "limit",
                DEFAULT_SCAN_LIMIT,
            ))
            .param(FunctionParameter::with_default("filter", String::new()))
            .param(FunctionParameter::with_default("filter_sql", String::new()))
            .param(FunctionParameter::with_default("using", String::new()))
            .param(FunctionParameter::with_default("score_threshold", f64::NAN))
            .param(FunctionParameter::with_default("hnsw_ef", 0_i64))
            .param(FunctionParameter::with_default("url", String::new()))
            .param(FunctionParameter::with_default("api_key", String::new()))
            .param(FunctionParameter::with_default("timeout_secs", 0_i64))
            .documentation(
                FunctionDocumentationBuilder::new()
                    .description(
                        "Typed payload scan for joins and GROUP BY. fields is 'name TYPE, ...' or a JSON object. Returns _qdrant_id, nullable _qdrant_score, and typed payload columns. With query, runs nearest search; without query, scrolls points. Projection pushdown fetches only used payload fields.",
                    )
                    .add_example(
                        "Typed join and aggregate",
                        "SELECT s.year, count(*) FROM qdrant_scan(collection := 'articles', fields := 'year BIGINT, color VARCHAR', filter_sql := 'year >= 2024', \"limit\" := 1000) s JOIN dimensions d ON s._qdrant_id = d.id GROUP BY s.year",
                    )
                    .add_category(CATEGORY),
            ),
        TypedScanTable,
    )
    .with_projection_pushdown(true)
    .register(extension)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sql_and_json_fields() {
        let fields = parse_fields("title VARCHAR, year BIGINT, score DOUBLE, ok BOOLEAN").unwrap();
        assert_eq!(fields.len(), 4);
        assert_eq!(fields[1].kind, FieldKind::BigInt);
        let json = parse_fields(r#"{"title":"TEXT","year":"INTEGER"}"#).unwrap();
        assert_eq!(json.len(), 2);
        assert!(parse_fields("year BIGINT, year DOUBLE").is_err());
        assert!(parse_fields("year BIGINT, YEAR DOUBLE").is_err());
        assert!(parse_fields("_qdrant_id VARCHAR").is_err());
        assert!(parse_fields("_QDRANT_ID VARCHAR").is_err());
        assert!(parse_fields("_Qdrant_Score DOUBLE").is_err());
        assert!(parse_fields("bad-name VARCHAR").is_err());
        assert!(parse_fields("a..b VARCHAR").is_err());
        assert!(parse_fields("a. VARCHAR").is_err());
        assert!(parse_fields(".a VARCHAR").is_err());
        assert!(parse_fields("year JSON").is_err());
        let nested = parse_fields("meta.kind VARCHAR, meta.score DOUBLE").unwrap();
        assert_eq!(nested[0].name, "meta.kind");
        let nested_json = parse_fields(r#"{"meta.kind":"TEXT"}"#).unwrap();
        assert_eq!(nested_json[0].name, "meta.kind");
    }

    #[test]
    fn nested_payload_paths_are_extracted() {
        let payload: Map<String, Value> =
            serde_json::from_str(r#"{"meta":{"kind":"snack","score":2},"top":1}"#).unwrap();
        assert_eq!(
            payload_value(&payload, "meta.kind"),
            Some(&Value::from("snack"))
        );
        assert_eq!(payload_value(&payload, "meta.score"), Some(&Value::from(2)));
        assert_eq!(payload_value(&payload, "top"), Some(&Value::from(1)));
        assert_eq!(payload_value(&payload, "meta.missing"), None);
        assert_eq!(payload_value(&payload, "top.deep"), None);
        assert_eq!(payload_value(&payload, "missing"), None);
    }

    #[test]
    fn payload_typing_is_strict() {
        assert_eq!(
            payload_i64(Some(&Value::from(42)), "year").unwrap(),
            Some(42)
        );
        assert_eq!(
            payload_i64(Some(&Value::from(42.0)), "year").unwrap(),
            Some(42)
        );
        assert!(payload_i64(Some(&Value::from("2024")), "year").is_err());
        assert_eq!(
            payload_f64(Some(&Value::from(1.5)), "price").unwrap(),
            Some(1.5)
        );
        assert!(payload_f64(Some(&Value::from("x")), "price").is_err());
        assert_eq!(
            payload_bool(Some(&Value::from(true)), "ok").unwrap(),
            Some(true)
        );
        assert!(payload_bool(Some(&Value::from(1)), "ok").is_err());
        assert_eq!(payload_string(None, "title").unwrap(), None);
        assert_eq!(
            payload_i64(Some(&Value::from(i64::MAX)), "big").unwrap(),
            Some(i64::MAX)
        );
        assert_eq!(
            payload_i64(Some(&Value::from(i64::MIN)), "big").unwrap(),
            Some(i64::MIN)
        );
        // 2^63 does not fit in i64 and must not silently saturate to i64::MAX.
        let too_big: Value = serde_json::from_str("9223372036854775808").unwrap();
        assert!(payload_i64(Some(&too_big), "big").is_err());
        let too_small: Value = serde_json::from_str("-1e19").unwrap();
        assert!(payload_i64(Some(&too_small), "big").is_err());
        assert!(payload_i64(Some(&Value::from(42.5)), "big").is_err());
    }
}

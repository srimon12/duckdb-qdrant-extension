//! Named-argument readers shared by the table functions.

use duckdb_neo::{
    FromValue, Result, bind_arguments::BindArguments, error::Error, types::List, value::Value,
};

use crate::types::dense_vector;

pub fn invalid(message: String) -> Error {
    Error::invalid_input(message)
}

pub fn failure(message: String) -> Error {
    Error::internal(message)
}

fn constant(arguments: &BindArguments<'_>, index: usize) -> Result<Option<Value>> {
    if index >= arguments.len()? {
        return Ok(None);
    }
    arguments.arg(index)?.value()
}

pub fn required_string(arguments: &BindArguments<'_>, index: usize, name: &str) -> Result<String> {
    let value = constant(arguments, index)?
        .ok_or_else(|| Error::invalid_input(format!("{name} is NULL or not constant")))?;
    let text = String::from_value(&value)?
        .ok_or_else(|| Error::invalid_input(format!("{name} is NULL")))?;
    if text.is_empty() {
        return Err(Error::invalid_input(format!("{name} is empty")));
    }
    Ok(text)
}

pub fn optional_string(arguments: &BindArguments<'_>, index: usize) -> Result<String> {
    let Some(value) = constant(arguments, index)? else {
        return Ok(String::new());
    };
    Ok(String::from_value(&value)?.unwrap_or_default())
}

pub fn optional_i64(arguments: &BindArguments<'_>, index: usize) -> Result<Option<i64>> {
    let Some(value) = constant(arguments, index)? else {
        return Ok(None);
    };
    i64::from_value(&value)
}

pub fn optional_f64(arguments: &BindArguments<'_>, index: usize) -> Result<Option<f64>> {
    let Some(value) = constant(arguments, index)? else {
        return Ok(None);
    };
    f64::from_value(&value)
}

pub fn positive_limit(arguments: &BindArguments<'_>, index: usize, default: i64) -> Result<u64> {
    let limit = optional_i64(arguments, index)?.unwrap_or(default);
    if limit <= 0 {
        return Err(Error::invalid_input("limit must be greater than 0"));
    }
    Ok(limit as u64)
}

pub fn score_threshold(arguments: &BindArguments<'_>, index: usize) -> Result<Option<f32>> {
    Ok(optional_f64(arguments, index)?
        .map(|value| value as f32)
        .filter(|value| value.is_finite()))
}

/// An explicit HNSW beam size. 0 keeps Qdrant's default.
pub fn optional_hnsw_ef(arguments: &BindArguments<'_>, index: usize) -> Result<Option<u64>> {
    match optional_i64(arguments, index)? {
        None | Some(0) => Ok(None),
        Some(value) if value > 0 => Ok(Some(value as u64)),
        Some(_) => Err(Error::invalid_input("hnsw_ef must be zero or greater")),
    }
}

/// A BM25 `k` or `b`. `NaN` and 0 mean "send no value", so Qdrant keeps its default.
pub fn bm25_weight(arguments: &BindArguments<'_>, index: usize) -> Result<Option<f32>> {
    Ok(optional_f64(arguments, index)?
        .map(|value| value as f32)
        .filter(|value| value.is_finite() && *value != 0.0))
}

pub fn required_vector(
    arguments: &BindArguments<'_>,
    index: usize,
    name: &str,
) -> Result<Vec<f32>> {
    dense_vector(number_list(arguments, index, name)?).map_err(invalid)
}

pub fn optional_vector(arguments: &BindArguments<'_>, index: usize) -> Result<Option<Vec<f32>>> {
    let Some(value) = constant(arguments, index)? else {
        return Ok(None);
    };
    let list = <List<f64>>::from_value(&value)?.unwrap_or_default().0;
    if list.is_empty() {
        return Ok(None);
    }
    dense_vector(list).map(Some).map_err(invalid)
}

pub fn string_list(arguments: &BindArguments<'_>, index: usize, name: &str) -> Result<Vec<String>> {
    let Some(value) = constant(arguments, index)? else {
        return Ok(Vec::new());
    };
    let list = <List<String>>::from_value(&value)?.unwrap_or_default().0;
    let mut texts = Vec::with_capacity(list.len());
    for (offset, item) in list.into_iter().enumerate() {
        let text = item.ok_or_else(|| {
            Error::invalid_input(format!("{name} contains NULL at index {offset}"))
        })?;
        texts.push(text);
    }
    Ok(texts)
}

fn number_list(
    arguments: &BindArguments<'_>,
    index: usize,
    name: &str,
) -> Result<Vec<Option<f64>>> {
    let value = constant(arguments, index)?
        .ok_or_else(|| Error::invalid_input(format!("{name} is NULL or not constant")))?;
    Ok(<List<f64>>::from_value(&value)?.unwrap_or_default().0)
}

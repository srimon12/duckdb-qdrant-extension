//! Session settings for Qdrant connections, safety gates, and budgets.
//!
//! A function argument wins over the setting. Defaults are the environment
//! values captured when the extension loads. `qdrant_api_key` stores an opaque
//! process-local token; the real key stays in a registry and is never returned
//! by `current_setting` or written to an error message.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use duckdb_neo::{
    DuckDBType, FromValue, Result, ToValue,
    connection::{Context, SettingScope},
    custom_option::{CustomOptionBuilder, CustomOptionCallbacks},
    error::Error,
    extension::Extension,
    value::Value,
};
use url::Url;

use crate::client::Endpoint;
use crate::types::{DEFAULT_TIMEOUT_SECS, DEFAULT_URL};

const KEY_PREFIX: &str = "qdrant-key-redacted:";
static NEXT_KEY_ID: AtomicU64 = AtomicU64::new(1);
static KEYS: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();

fn keys() -> &'static Mutex<HashMap<String, String>> {
    KEYS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn redact_key(raw: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }
    let Ok(mut registry) = keys().lock() else {
        return format!("{KEY_PREFIX}unavailable");
    };
    if raw.starts_with(KEY_PREFIX)
        && let Some(existing) = registry.get(raw)
        && existing == raw
    {
        return raw.to_string();
    }
    if raw.starts_with(KEY_PREFIX) && registry.contains_key(raw) {
        return raw.to_string();
    }
    let id = NEXT_KEY_ID.fetch_add(1, Ordering::Relaxed);
    let token = format!("{KEY_PREFIX}{id}");
    registry.insert(token.clone(), raw.to_string());
    token
}

fn resolve_key(text: &str) -> std::result::Result<Option<String>, String> {
    if text.is_empty() {
        return Ok(None);
    }
    if !text.starts_with(KEY_PREFIX) {
        return Ok(Some(text.to_string()));
    }
    let registry = keys()
        .lock()
        .map_err(|_| "qdrant api key registry lock poisoned".to_string())?;
    registry
        .get(text)
        .cloned()
        .map(Some)
        .ok_or_else(|| "unknown qdrant api key token; set qdrant_api_key again".to_string())
}

struct AcceptUrl;
struct AcceptKey;
struct AcceptTimeout;
struct AcceptPayload;
struct AcceptHosts;
struct AcceptPath;
struct AcceptProxy;
struct AcceptFlag;
struct AcceptCount;

impl CustomOptionCallbacks for AcceptUrl {
    fn update(
        &self,
        _context: &Context,
        value: Value,
        _scope: SettingScope,
        is_reset: bool,
    ) -> Result<Value> {
        if is_reset {
            return Ok(value);
        }
        let text = String::from_value(&value)?.unwrap_or_default();
        validate_url(&text).map_err(Error::invalid_input)?;
        Ok(value)
    }
}

impl CustomOptionCallbacks for AcceptKey {
    fn update(
        &self,
        _context: &Context,
        value: Value,
        _scope: SettingScope,
        _is_reset: bool,
    ) -> Result<Value> {
        let text = String::from_value(&value)?.unwrap_or_default();
        let token = redact_key(&text);
        token.value(_context)
    }
}

impl CustomOptionCallbacks for AcceptTimeout {
    fn update(
        &self,
        _context: &Context,
        value: Value,
        _scope: SettingScope,
        is_reset: bool,
    ) -> Result<Value> {
        if is_reset {
            return Ok(value);
        }
        match i64::from_value(&value)? {
            Some(seconds) if seconds > 0 => Ok(value),
            _ => Err(Error::invalid_input(
                "qdrant_timeout_secs must be greater than 0",
            )),
        }
    }
}

impl CustomOptionCallbacks for AcceptPayload {
    fn update(
        &self,
        _context: &Context,
        value: Value,
        _scope: SettingScope,
        _is_reset: bool,
    ) -> Result<Value> {
        Ok(value)
    }
}

impl CustomOptionCallbacks for AcceptHosts {
    fn update(
        &self,
        _context: &Context,
        value: Value,
        _scope: SettingScope,
        _is_reset: bool,
    ) -> Result<Value> {
        let text = String::from_value(&value)?.unwrap_or_default();
        validate_allow_hosts(&text).map_err(Error::invalid_input)?;
        Ok(value)
    }
}

impl CustomOptionCallbacks for AcceptPath {
    fn update(
        &self,
        _context: &Context,
        value: Value,
        _scope: SettingScope,
        _is_reset: bool,
    ) -> Result<Value> {
        Ok(value)
    }
}

impl CustomOptionCallbacks for AcceptProxy {
    fn update(
        &self,
        _context: &Context,
        value: Value,
        _scope: SettingScope,
        is_reset: bool,
    ) -> Result<Value> {
        if is_reset {
            return Ok(value);
        }
        let text = String::from_value(&value)?.unwrap_or_default();
        validate_proxy(&text).map_err(Error::invalid_input)?;
        Ok(value)
    }
}

impl CustomOptionCallbacks for AcceptFlag {
    fn update(
        &self,
        _context: &Context,
        value: Value,
        _scope: SettingScope,
        _is_reset: bool,
    ) -> Result<Value> {
        Ok(value)
    }
}

impl CustomOptionCallbacks for AcceptCount {
    fn update(
        &self,
        _context: &Context,
        value: Value,
        _scope: SettingScope,
        is_reset: bool,
    ) -> Result<Value> {
        if is_reset {
            return Ok(value);
        }
        match i64::from_value(&value)? {
            Some(number) if number >= 0 => Ok(value),
            _ => Err(Error::invalid_input("setting must be zero or greater")),
        }
    }
}

pub fn register(extension: &Extension) -> Result<()> {
    let url_default = std::env::var("QDRANT_URL").unwrap_or_else(|_| DEFAULT_URL.to_string());
    validate_url(&url_default).map_err(Error::invalid_input)?;
    let key_default = redact_key(&std::env::var("QDRANT_API_KEY").unwrap_or_default());
    let hosts_default = std::env::var("QDRANT_ALLOWED_HOSTS").unwrap_or_default();
    let ca_default = std::env::var("QDRANT_CA_CERT_PATH").unwrap_or_default();
    let proxy_default = std::env::var("QDRANT_PROXY").unwrap_or_default();
    validate_proxy(&proxy_default).map_err(Error::invalid_input)?;
    let writes_default = env_flag("QDRANT_ALLOW_WRITES");
    let insecure_default = env_flag("QDRANT_ALLOW_INSECURE_HTTP");

    CustomOptionBuilder::new(
        "qdrant_url",
        "gRPC URL of the Qdrant server",
        String::logical_type(extension)?,
        AcceptUrl,
    )
    .default_value(url_default.value(extension)?)
    .default_scope(SettingScope::Session)
    .register(extension)?;

    CustomOptionBuilder::new(
        "qdrant_api_key",
        "Qdrant API key. Stored as an opaque token and redacted from current_setting.",
        String::logical_type(extension)?,
        AcceptKey,
    )
    .default_value(key_default.value(extension)?)
    .default_scope(SettingScope::Session)
    .register(extension)?;

    CustomOptionBuilder::new(
        "qdrant_timeout_secs",
        "Qdrant client timeout in seconds",
        i64::logical_type(extension)?,
        AcceptTimeout,
    )
    .default_value((DEFAULT_TIMEOUT_SECS as i64).value(extension)?)
    .default_scope(SettingScope::Session)
    .register(extension)?;

    CustomOptionBuilder::new(
        "qdrant_with_payload",
        "Return point payloads as JSON",
        bool::logical_type(extension)?,
        AcceptPayload,
    )
    .default_value(true.value(extension)?)
    .default_scope(SettingScope::Session)
    .register(extension)?;

    CustomOptionBuilder::new(
        "qdrant_allow_hosts",
        "Comma-separated endpoint allowlist (host, host:port, or *.domain). Empty allows any valid host.",
        String::logical_type(extension)?,
        AcceptHosts,
    )
    .default_value(hosts_default.value(extension)?)
    .default_scope(SettingScope::Session)
    .register(extension)?;

    CustomOptionBuilder::new(
        "qdrant_allow_insecure_http",
        "Allow plaintext http:// to non-loopback hosts. Default false.",
        bool::logical_type(extension)?,
        AcceptFlag,
    )
    .default_value(insecure_default.value(extension)?)
    .default_scope(SettingScope::Session)
    .register(extension)?;

    CustomOptionBuilder::new(
        "qdrant_ca_cert_path",
        "PEM file with extra TLS CA certificates for https endpoints",
        String::logical_type(extension)?,
        AcceptPath,
    )
    .default_value(ca_default.value(extension)?)
    .default_scope(SettingScope::Session)
    .register(extension)?;

    CustomOptionBuilder::new(
        "qdrant_proxy",
        "HTTP CONNECT proxy URL (http://host:port) for gRPC connections",
        String::logical_type(extension)?,
        AcceptProxy,
    )
    .default_value(proxy_default.value(extension)?)
    .default_scope(SettingScope::Session)
    .register(extension)?;

    CustomOptionBuilder::new(
        "qdrant_allow_writes",
        "Allow qdrant_upsert and qdrant_upsert_one. Default false (read-only).",
        bool::logical_type(extension)?,
        AcceptFlag,
    )
    .default_value(writes_default.value(extension)?)
    .default_scope(SettingScope::Session)
    .register(extension)?;

    CustomOptionBuilder::new(
        "qdrant_max_points",
        "Maximum rows or points one call may request. 0 disables the budget.",
        i64::logical_type(extension)?,
        AcceptCount,
    )
    .default_value((100_000_i64).value(extension)?)
    .default_scope(SettingScope::Session)
    .register(extension)?;

    CustomOptionBuilder::new(
        "qdrant_deadline_ms",
        "Overall wall-clock deadline for paged calls in milliseconds. 0 disables it.",
        i64::logical_type(extension)?,
        AcceptCount,
    )
    .default_value(0_i64.value(extension)?)
    .default_scope(SettingScope::Session)
    .register(extension)?;
    Ok(())
}

fn env_flag(name: &str) -> bool {
    matches!(
        std::env::var(name)
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "1" | "true" | "yes" | "on"
    )
}

pub fn validate_url(text: &str) -> std::result::Result<Url, String> {
    if text.trim().is_empty() {
        return Err("qdrant_url is empty".to_string());
    }
    if text != text.trim() {
        return Err("qdrant_url must not have leading or trailing whitespace".to_string());
    }
    let url = Url::parse(text).map_err(|err| format!("invalid qdrant_url: {err}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("qdrant_url scheme must be http or https".to_string());
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err("qdrant_url needs a host".to_string());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("qdrant_url must not contain credentials".to_string());
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err("qdrant_url must not contain a query or fragment".to_string());
    }
    if !url.path().is_empty() && url.path() != "/" {
        return Err("qdrant_url must not contain a path".to_string());
    }
    Ok(url)
}

fn validate_allow_hosts(text: &str) -> std::result::Result<(), String> {
    for entry in text.split(',') {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        if entry.chars().any(|ch| ch.is_whitespace() || ch == '/') {
            return Err(format!("invalid qdrant_allow_hosts entry: {entry}"));
        }
    }
    Ok(())
}

pub fn validate_proxy(text: &str) -> std::result::Result<(), String> {
    if text.trim().is_empty() {
        return Ok(());
    }
    let url = Url::parse(text).map_err(|err| format!("invalid qdrant_proxy URL: {err}"))?;
    if url.scheme() != "http" {
        return Err("qdrant_proxy must use the http:// scheme".to_string());
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err("qdrant_proxy needs a host".to_string());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("qdrant_proxy credentials are not supported".to_string());
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err("qdrant_proxy must not contain a query or fragment".to_string());
    }
    if !url.path().is_empty() && url.path() != "/" {
        return Err("qdrant_proxy must not contain a path".to_string());
    }
    Ok(())
}

fn host_allowed(url: &Url, allow_hosts: &str) -> bool {
    let patterns: Vec<&str> = allow_hosts
        .split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .collect();
    if patterns.is_empty() {
        return true;
    }
    let host = url
        .host_str()
        .unwrap_or_default()
        .trim_matches(['[', ']'])
        .to_ascii_lowercase();
    let port = url.port_or_known_default();
    patterns.into_iter().any(|pattern| {
        let pattern = pattern.to_ascii_lowercase();
        if pattern == "*" {
            return true;
        }
        if let Some(suffix) = pattern.strip_prefix("*.") {
            return host.ends_with(&format!(".{suffix}"));
        }
        let (pattern_host, pattern_port) = match pattern.rsplit_once(':') {
            Some((host, port)) if !host.contains(':') => {
                (host.to_string(), port.parse::<u16>().ok())
            }
            _ => (pattern.clone(), None),
        };
        if pattern_host.trim_matches(['[', ']']) != host {
            return false;
        }
        pattern_port.is_none_or(|wanted| Some(wanted) == port)
    })
}

fn is_loopback(url: &Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.trim_matches(['[', ']']);
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<IpAddr>()
            .is_ok_and(|address| address.is_loopback())
}

pub fn endpoint(
    context: &Context,
    url_arg: &str,
    api_key_arg: &str,
    timeout_arg: Option<i64>,
) -> Result<Endpoint> {
    let url_text = if url_arg.is_empty() {
        setting_string(context, "qdrant_url")?
    } else {
        url_arg.to_string()
    };
    let url = validate_url(&url_text).map_err(Error::invalid_input)?;
    let allow_hosts = setting_string(context, "qdrant_allow_hosts")?;
    if !host_allowed(&url, &allow_hosts) {
        return Err(Error::invalid_input(format!(
            "qdrant host {} is not in qdrant_allow_hosts",
            url.host_str().unwrap_or_default()
        )));
    }
    if url.scheme() == "http"
        && !is_loopback(&url)
        && !setting_bool(context, "qdrant_allow_insecure_http")?
    {
        return Err(Error::invalid_input(
            "plaintext http to a non-loopback qdrant host is disabled; use https or SET qdrant_allow_insecure_http = true",
        ));
    }
    let key_text = if api_key_arg.is_empty() {
        setting_string(context, "qdrant_api_key")?
    } else {
        api_key_arg.to_string()
    };
    let api_key = resolve_key(&key_text).map_err(Error::invalid_input)?;
    let timeout_secs = match timeout_arg {
        Some(seconds) if seconds > 0 => seconds as u64,
        Some(_) => return Err(Error::invalid_input("timeout_secs must be greater than 0")),
        None => {
            let seconds =
                setting_i64(context, "qdrant_timeout_secs")?.unwrap_or(DEFAULT_TIMEOUT_SECS as i64);
            if seconds <= 0 {
                return Err(Error::invalid_input(
                    "qdrant_timeout_secs must be greater than 0",
                ));
            }
            seconds as u64
        }
    };
    let ca_cert_path = setting_string(context, "qdrant_ca_cert_path")?
        .trim()
        .to_string();
    if !ca_cert_path.is_empty() && url.scheme() == "https" {
        std::fs::metadata(&ca_cert_path).map_err(|err| {
            Error::invalid_input(format!(
                "cannot read qdrant_ca_cert_path {ca_cert_path}: {err}"
            ))
        })?;
    }
    let proxy = setting_string(context, "qdrant_proxy")?.trim().to_string();
    if !proxy.is_empty() {
        validate_proxy(&proxy).map_err(Error::invalid_input)?;
    }
    let max_points = setting_i64(context, "qdrant_max_points")?.unwrap_or(100_000);
    if max_points < 0 {
        return Err(Error::invalid_input(
            "qdrant_max_points must be zero or greater",
        ));
    }
    let deadline_ms = setting_i64(context, "qdrant_deadline_ms")?.unwrap_or(0);
    if deadline_ms < 0 {
        return Err(Error::invalid_input(
            "qdrant_deadline_ms must be zero or greater",
        ));
    }
    Ok(Endpoint {
        url: url.to_string(),
        api_key,
        timeout_secs,
        ca_cert_path: (!ca_cert_path.is_empty()).then_some(ca_cert_path),
        proxy: (!proxy.is_empty()).then_some(proxy),
        max_points: max_points as u64,
        deadline_ms: deadline_ms as u64,
    })
}

pub fn with_payload(context: &Context) -> Result<bool> {
    setting_bool(context, "qdrant_with_payload")
}

pub fn require_writes(context: &Context) -> Result<()> {
    if setting_bool(context, "qdrant_allow_writes")? {
        return Ok(());
    }
    Err(Error::invalid_input(
        "Qdrant writes are disabled; run SET qdrant_allow_writes = true first",
    ))
}

pub fn setting_bool(context: &Context, name: &str) -> Result<bool> {
    let (value, _) = context.config()?.get_value(name)?;
    Ok(bool::from_value(&value)?.unwrap_or(false))
}

pub fn setting_string(context: &Context, name: &str) -> Result<String> {
    let (value, _) = context.config()?.get_value(name)?;
    Ok(String::from_value(&value)?.unwrap_or_default())
}

pub fn setting_i64(context: &Context, name: &str) -> Result<Option<i64>> {
    let (value, _) = context.config()?.get_value(name)?;
    i64::from_value(&value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_validation_rejects_unsafe_shapes() {
        assert!(validate_url("http://localhost:6334").is_ok());
        assert!(validate_url("https://example.com:6334").is_ok());
        assert!(validate_url("ftp://example.com").is_err());
        assert!(validate_url("http://user:pass@example.com:6334").is_err());
        assert!(validate_url("http://example.com:6334?x=1").is_err());
        assert!(validate_url("http://example.com:6334/path").is_err());
        assert!(validate_url("").is_err());
    }

    #[test]
    fn allowlist_matches_host_port_and_wildcards() {
        let url = validate_url("https://db.example.com:6334").unwrap();
        assert!(host_allowed(&url, ""));
        assert!(host_allowed(&url, "db.example.com"));
        assert!(host_allowed(&url, "db.example.com:6334"));
        assert!(host_allowed(&url, "*.example.com"));
        assert!(!host_allowed(&url, "other.example.com"));
        assert!(!host_allowed(&url, "db.example.com:6333"));
    }

    #[test]
    fn loopback_detection() {
        assert!(is_loopback(&validate_url("http://localhost:6334").unwrap()));
        assert!(is_loopback(&validate_url("http://127.0.0.1:6334").unwrap()));
        assert!(is_loopback(&validate_url("http://[::1]:6334").unwrap()));
        assert!(!is_loopback(
            &validate_url("http://example.com:6334").unwrap()
        ));
    }

    #[test]
    fn keys_redact_and_resolve() {
        let token = redact_key("super-secret");
        assert!(token.starts_with(KEY_PREFIX));
        assert!(!token.contains("super-secret"));
        assert_eq!(
            resolve_key(&token).unwrap().as_deref(),
            Some("super-secret")
        );
        assert_eq!(resolve_key("plain").unwrap().as_deref(), Some("plain"));
        assert!(resolve_key("qdrant-key-redacted:999999").is_err());
    }
}

//! Session settings for Qdrant connections, safety gates, and budgets.
//!
//! A function argument wins over the setting. Defaults are the environment
//! values captured when the extension loads. `qdrant_api_key` stores an opaque
//! process-local token; the real key stays in a registry and is never returned
//! by `current_setting` or written to an error message.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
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
use crate::types::{
    DEFAULT_DEADLINE_MS, DEFAULT_MAX_CONCURRENT_CALLS, DEFAULT_MAX_POINTS,
    DEFAULT_MAX_REQUEST_BYTES, DEFAULT_MAX_RESPONSE_BYTES, DEFAULT_TIMEOUT_SECS, DEFAULT_URL,
};

const KEY_PREFIX: &str = "qdrant-key-redacted:";
/// Distinct keys kept in the process-local registry. Reusing a key or its token
/// does not consume a slot; exceeding the limit returns a clear error instead of
/// growing memory without bound.
const MAX_KEYS: usize = 1024;
static KEYS: OnceLock<Mutex<KeyStore>> = OnceLock::new();

#[derive(Default)]
struct KeyStore {
    next_id: u64,
    token_to_key: HashMap<String, String>,
    key_to_token: HashMap<String, String>,
}

impl KeyStore {
    fn redact(&mut self, raw: &str, max_keys: usize) -> std::result::Result<String, String> {
        if raw.is_empty() {
            return Ok(String::new());
        }
        if let Some(token) = self.key_to_token.get(raw) {
            return Ok(token.clone());
        }
        if raw.starts_with(KEY_PREFIX) && self.token_to_key.contains_key(raw) {
            return Ok(raw.to_string());
        }
        if self.token_to_key.len() >= max_keys {
            return Err(format!(
                "too many distinct qdrant api keys in this process (limit {max_keys}); restart or reuse a key"
            ));
        }
        let mut id = self.next_id.max(1);
        let token = loop {
            let candidate = format!("{KEY_PREFIX}{id}");
            id += 1;
            if !self.token_to_key.contains_key(&candidate)
                && !self.key_to_token.contains_key(&candidate)
            {
                break candidate;
            }
        };
        self.next_id = id;
        self.token_to_key.insert(token.clone(), raw.to_string());
        self.key_to_token.insert(raw.to_string(), token.clone());
        Ok(token)
    }

    fn resolve(&self, text: &str) -> std::result::Result<Option<String>, String> {
        if text.is_empty() {
            return Ok(None);
        }
        if !text.starts_with(KEY_PREFIX) {
            return Ok(Some(text.to_string()));
        }
        self.token_to_key
            .get(text)
            .cloned()
            .map(Some)
            .ok_or_else(|| "unknown qdrant api key token; set qdrant_api_key again".to_string())
    }
}

fn keys() -> &'static Mutex<KeyStore> {
    KEYS.get_or_init(|| Mutex::new(KeyStore::default()))
}

fn redact_key(raw: &str) -> std::result::Result<String, String> {
    keys()
        .lock()
        .map_err(|_| "qdrant api key registry lock poisoned".to_string())?
        .redact(raw, MAX_KEYS)
}

fn resolve_key(text: &str) -> std::result::Result<Option<String>, String> {
    keys()
        .lock()
        .map_err(|_| "qdrant api key registry lock poisoned".to_string())?
        .resolve(text)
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
        let token = redact_key(&text).map_err(Error::invalid_input)?;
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
    let key_default = redact_key(&std::env::var("QDRANT_API_KEY").unwrap_or_default())
        .map_err(Error::invalid_input)?;
    let hosts_default = std::env::var("QDRANT_ALLOW_HOSTS")
        .or_else(|_| std::env::var("QDRANT_ALLOWED_HOSTS"))
        .unwrap_or_default();
    validate_allow_hosts(&hosts_default).map_err(Error::invalid_input)?;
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
    .default_value((DEFAULT_MAX_POINTS as i64).value(extension)?)
    .default_scope(SettingScope::Session)
    .register(extension)?;

    CustomOptionBuilder::new(
        "qdrant_deadline_ms",
        "Overall wall-clock deadline for a call in milliseconds. Default 300000; 0 disables it.",
        i64::logical_type(extension)?,
        AcceptCount,
    )
    .default_value((DEFAULT_DEADLINE_MS as i64).value(extension)?)
    .default_scope(SettingScope::Session)
    .register(extension)?;

    CustomOptionBuilder::new(
        "qdrant_max_request_bytes",
        "Maximum encoded gRPC request size in bytes. 0 disables the limit.",
        i64::logical_type(extension)?,
        AcceptCount,
    )
    .default_value((DEFAULT_MAX_REQUEST_BYTES as i64).value(extension)?)
    .default_scope(SettingScope::Session)
    .register(extension)?;

    CustomOptionBuilder::new(
        "qdrant_max_response_bytes",
        "Maximum decoded gRPC response size in bytes. 0 disables the limit.",
        i64::logical_type(extension)?,
        AcceptCount,
    )
    .default_value((DEFAULT_MAX_RESPONSE_BYTES as i64).value(extension)?)
    .default_scope(SettingScope::Session)
    .register(extension)?;

    CustomOptionBuilder::new(
        "qdrant_max_concurrent_calls",
        "Maximum in-flight Qdrant RPCs for this limit value. Default 8; 0 disables the limiter.",
        i64::logical_type(extension)?,
        AcceptCount,
    )
    .default_value((DEFAULT_MAX_CONCURRENT_CALLS as i64).value(extension)?)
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
    if url.port() == Some(0) {
        return Err("qdrant_url port must be between 1 and 65535".to_string());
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

#[derive(Debug, Clone, PartialEq, Eq)]
struct HostPattern {
    wildcard: bool,
    host: String,
    port: Option<u16>,
}

fn parse_port(text: &str, entry: &str) -> std::result::Result<u16, String> {
    let port = text
        .parse::<u16>()
        .map_err(|_| format!("invalid port in qdrant_allow_hosts entry: {entry}"))?;
    if port == 0 {
        return Err(format!("invalid port in qdrant_allow_hosts entry: {entry}"));
    }
    Ok(port)
}

/// Normalize an IP or domain host: lowercase, strip brackets and a trailing
/// root dot, and apply IDNA through the URL parser. Empty or invalid hosts fail.
fn normalized_host(host: &str) -> std::result::Result<String, String> {
    let host = host.trim_matches(['[', ']']);
    if host.is_empty() {
        return Err("host is empty".to_string());
    }
    if let Ok(ip) = host.parse::<Ipv6Addr>() {
        return Ok(ip.to_string());
    }
    if let Ok(ip) = host.parse::<Ipv4Addr>() {
        return Ok(ip.to_string());
    }
    let trimmed = host.trim_end_matches('.');
    if trimmed.is_empty() {
        return Err("host is empty".to_string());
    }
    let parsed =
        Url::parse(&format!("http://{trimmed}")).map_err(|_| format!("invalid host {host}"))?;
    if parsed.port().is_some()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.path() != "/"
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(format!("invalid host {host}"));
    }
    let normalized = parsed
        .host_str()
        .ok_or_else(|| format!("invalid host {host}"))?;
    Ok(normalized
        .trim_matches(['[', ']'])
        .trim_end_matches('.')
        .to_ascii_lowercase())
}

fn normalized_url_host(url: &Url) -> String {
    let host = url.host_str().unwrap_or_default();
    normalized_host(host).unwrap_or_else(|_| {
        host.trim_matches(['[', ']'])
            .trim_end_matches('.')
            .to_ascii_lowercase()
    })
}

fn parse_allow_hosts(text: &str) -> std::result::Result<Vec<HostPattern>, String> {
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    let mut patterns = Vec::new();
    for raw_entry in text.split(',') {
        let entry = raw_entry.trim();
        if entry.is_empty() {
            continue;
        }
        if entry
            .chars()
            .any(|ch| ch.is_whitespace() || matches!(ch, '/' | '@' | '?' | '#' | '\\'))
        {
            return Err(format!("invalid qdrant_allow_hosts entry: {entry}"));
        }
        let (wildcard, rest) = if let Some(suffix) = entry.strip_prefix("*.") {
            (true, suffix)
        } else if entry.contains('*') {
            return Err(format!("invalid qdrant_allow_hosts entry: {entry}"));
        } else {
            (false, entry)
        };
        if rest.is_empty() {
            return Err(format!("invalid qdrant_allow_hosts entry: {entry}"));
        }
        let (host_part, port) = if rest.starts_with('[') {
            let Some(end) = rest.find(']') else {
                return Err(format!("invalid qdrant_allow_hosts entry: {entry}"));
            };
            let after = &rest[end + 1..];
            let port = if after.is_empty() {
                None
            } else if let Some(port_text) = after.strip_prefix(':') {
                Some(parse_port(port_text, entry)?)
            } else {
                return Err(format!("invalid qdrant_allow_hosts entry: {entry}"));
            };
            (rest[1..end].to_string(), port)
        } else if rest.parse::<Ipv6Addr>().is_ok() {
            (rest.to_string(), None)
        } else if let Some((host, port_text)) = rest.rsplit_once(':') {
            if host.is_empty() || host.contains(':') {
                return Err(format!("invalid qdrant_allow_hosts entry: {entry}"));
            }
            (host.to_string(), Some(parse_port(port_text, entry)?))
        } else {
            (rest.to_string(), None)
        };
        let host = normalized_host(&host_part)
            .map_err(|_| format!("invalid qdrant_allow_hosts entry: {entry}"))?;
        if wildcard && host.parse::<IpAddr>().is_ok() {
            return Err(format!(
                "wildcard qdrant_allow_hosts entry must name a domain: {entry}"
            ));
        }
        patterns.push(HostPattern {
            wildcard,
            host,
            port,
        });
    }
    if patterns.is_empty() {
        return Err("qdrant_allow_hosts must contain at least one host".to_string());
    }
    Ok(patterns)
}

fn validate_allow_hosts(text: &str) -> std::result::Result<(), String> {
    parse_allow_hosts(text).map(|_| ())
}

pub fn validate_proxy(text: &str) -> std::result::Result<(), String> {
    if text.trim().is_empty() {
        return Ok(());
    }
    if text != text.trim() {
        return Err("qdrant_proxy must not have leading or trailing whitespace".to_string());
    }
    let url = Url::parse(text).map_err(|err| format!("invalid qdrant_proxy URL: {err}"))?;
    if url.scheme() != "http" {
        return Err("qdrant_proxy must use the http:// scheme".to_string());
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err("qdrant_proxy needs a host".to_string());
    }
    if url.port() == Some(0) {
        return Err("qdrant_proxy port must be between 1 and 65535".to_string());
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
    let Ok(patterns) = parse_allow_hosts(allow_hosts) else {
        return false;
    };
    if patterns.is_empty() {
        return true;
    }
    let host = normalized_url_host(url);
    let port = url.port_or_known_default();
    patterns.into_iter().any(|pattern| {
        let host_matches = if pattern.wildcard {
            host.ends_with(&format!(".{}", pattern.host))
        } else {
            host == pattern.host
        };
        host_matches && pattern.port.is_none_or(|wanted| Some(wanted) == port)
    })
}

fn is_loopback(url: &Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host
        .trim_matches(['[', ']'])
        .trim_end_matches('.')
        .to_ascii_lowercase();
    host == "localhost"
        || host
            .parse::<IpAddr>()
            .is_ok_and(|address| address.is_loopback())
}

fn validate_ca_bundle(path: &str) -> std::result::Result<(), String> {
    use rustls::pki_types::pem::PemObject;
    let bytes = std::fs::read(path)
        .map_err(|err| format!("cannot read qdrant_ca_cert_path {path}: {err}"))?;
    let certs = rustls::pki_types::CertificateDer::pem_reader_iter(&mut std::io::Cursor::new(
        bytes.as_slice(),
    ))
    .collect::<std::result::Result<Vec<_>, _>>()
    .map_err(|err| format!("qdrant_ca_cert_path {path} is not valid PEM: {err}"))?;
    if certs.is_empty() {
        return Err(format!(
            "qdrant_ca_cert_path {path} contains no PEM CERTIFICATE block"
        ));
    }
    let mut roots = rustls::RootCertStore::empty();
    for cert in certs {
        roots.add(cert).map_err(|err| {
            format!("qdrant_ca_cert_path {path} contains an invalid certificate: {err}")
        })?;
    }
    Ok(())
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
        validate_ca_bundle(&ca_cert_path).map_err(Error::invalid_input)?;
    }
    let proxy = setting_string(context, "qdrant_proxy")?.trim().to_string();
    if !proxy.is_empty() {
        validate_proxy(&proxy).map_err(Error::invalid_input)?;
    }
    let max_points =
        setting_i64(context, "qdrant_max_points")?.unwrap_or(DEFAULT_MAX_POINTS as i64);
    if max_points < 0 {
        return Err(Error::invalid_input(
            "qdrant_max_points must be zero or greater",
        ));
    }
    let deadline_ms =
        setting_i64(context, "qdrant_deadline_ms")?.unwrap_or(DEFAULT_DEADLINE_MS as i64);
    if deadline_ms < 0 {
        return Err(Error::invalid_input(
            "qdrant_deadline_ms must be zero or greater",
        ));
    }
    let max_request_bytes = setting_i64(context, "qdrant_max_request_bytes")?
        .unwrap_or(DEFAULT_MAX_REQUEST_BYTES as i64);
    if max_request_bytes < 0 {
        return Err(Error::invalid_input(
            "qdrant_max_request_bytes must be zero or greater",
        ));
    }
    let max_response_bytes = setting_i64(context, "qdrant_max_response_bytes")?
        .unwrap_or(DEFAULT_MAX_RESPONSE_BYTES as i64);
    if max_response_bytes < 0 {
        return Err(Error::invalid_input(
            "qdrant_max_response_bytes must be zero or greater",
        ));
    }
    let max_concurrent_calls = setting_i64(context, "qdrant_max_concurrent_calls")?
        .unwrap_or(DEFAULT_MAX_CONCURRENT_CALLS as i64);
    if max_concurrent_calls < 0 {
        return Err(Error::invalid_input(
            "qdrant_max_concurrent_calls must be zero or greater",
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
        max_request_bytes: max_request_bytes as u64,
        max_response_bytes: max_response_bytes as u64,
        max_concurrent_calls: max_concurrent_calls as u64,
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
        assert!(validate_url("HTTP://LOCALHOST:6334").is_ok());
        assert!(validate_url("http://[::1]:6334").is_ok());
        assert!(validate_url("ftp://example.com").is_err());
        assert!(validate_url("http://user:pass@example.com:6334").is_err());
        assert!(validate_url("http://example.com:6334?x=1").is_err());
        assert!(validate_url("http://example.com:6334#frag").is_err());
        assert!(validate_url("http://example.com:6334/path").is_err());
        assert!(validate_url("http://example.com:0").is_err());
        assert!(validate_url(" http://localhost:6334").is_err());
        assert!(validate_url("").is_err());
    }

    #[test]
    fn allowlist_matches_host_port_wildcards_ipv6_and_idn() {
        let url = validate_url("https://db.example.com:6334").unwrap();
        assert!(host_allowed(&url, ""));
        assert!(host_allowed(&url, "db.example.com"));
        assert!(host_allowed(&url, "DB.EXAMPLE.COM:6334"));
        assert!(host_allowed(&url, "*.example.com"));
        assert!(host_allowed(&url, "*.example.com:6334"));
        assert!(!host_allowed(&url, "*.example.com:6333"));
        assert!(!host_allowed(&url, "other.example.com"));
        assert!(!host_allowed(&url, "db.example.com:6333"));
        assert!(!host_allowed(&url, "example.com"));

        let trailing = validate_url("https://db.example.com.:6334").unwrap();
        assert!(host_allowed(&trailing, "db.example.com"));
        assert!(host_allowed(&trailing, "db.example.com:6334"));
        assert!(host_allowed(&trailing, "*.example.com"));

        let ipv6 = validate_url("https://[::1]:6334").unwrap();
        assert!(host_allowed(&ipv6, "[::1]:6334"));
        assert!(host_allowed(&ipv6, "[0:0:0:0:0:0:0:1]:6334"));
        assert!(host_allowed(&ipv6, "::1"));
        assert!(!host_allowed(&ipv6, "[::1]:6333"));

        let idn = validate_url("https://m\u{00fc}nchen.example:6334").unwrap();
        assert!(host_allowed(&idn, "xn--mnchen-3ya.example"));
        assert!(host_allowed(&idn, "M\u{00dc}NCHEN.example:6334"));
        assert!(!host_allowed(&idn, "*.other.example"));

        assert!(!host_allowed(&url, "db.example.com:notaport"));
        assert!(!host_allowed(&url, "*"));
        assert!(!host_allowed(&url, "db.example.com, bad:port"));
        assert!(!host_allowed(&url, ","));
    }

    #[test]
    fn allowlist_validation_rejects_bad_entries() {
        assert!(validate_allow_hosts("").is_ok());
        assert!(validate_allow_hosts("localhost, db.example.com:6334, *.example.com").is_ok());
        assert!(validate_allow_hosts("[::1]:6334").is_ok());
        assert!(validate_allow_hosts("host:notaport").is_err());
        assert!(validate_allow_hosts("host:0").is_err());
        assert!(validate_allow_hosts("host:99999").is_err());
        assert!(validate_allow_hosts(":6334").is_err());
        assert!(validate_allow_hosts("*").is_err());
        assert!(validate_allow_hosts("*.example.com:bad").is_err());
        assert!(validate_allow_hosts("*.127.0.0.1").is_err());
        assert!(validate_allow_hosts("http://host").is_err());
        assert!(validate_allow_hosts("user@host").is_err());
        assert!(validate_allow_hosts("[::1").is_err());
        assert!(validate_allow_hosts(",").is_err());
        assert!(validate_allow_hosts(" , , ").is_err());
        assert!(validate_allow_hosts(",,,").is_err());
    }

    #[test]
    fn proxy_validation_rejects_bad_shapes() {
        assert!(validate_proxy("http://127.0.0.1:8080").is_ok());
        assert!(validate_proxy("http://[::1]:8080").is_ok());
        assert!(validate_proxy("").is_ok());
        assert!(validate_proxy("https://127.0.0.1:8080").is_err());
        assert!(validate_proxy("http://user:pass@127.0.0.1:8080").is_err());
        assert!(validate_proxy("http://127.0.0.1:0").is_err());
        assert!(validate_proxy("http://127.0.0.1:8080/path").is_err());
        assert!(validate_proxy("http://127.0.0.1:8080?x=1").is_err());
        assert!(validate_proxy(" http://127.0.0.1:8080").is_err());
    }

    #[test]
    fn loopback_detection() {
        assert!(is_loopback(&validate_url("http://localhost:6334").unwrap()));
        assert!(is_loopback(
            &validate_url("http://localhost.:6334").unwrap()
        ));
        assert!(is_loopback(&validate_url("http://127.0.0.1:6334").unwrap()));
        assert!(is_loopback(&validate_url("http://[::1]:6334").unwrap()));
        assert!(!is_loopback(
            &validate_url("http://example.com:6334").unwrap()
        ));
        assert!(!is_loopback(&validate_url("http://0.0.0.0:6334").unwrap()));
    }

    #[test]
    fn keys_redact_resolve_and_reuse_tokens() {
        let mut store = KeyStore::default();
        let token = store.redact("super-secret", MAX_KEYS).unwrap();
        assert!(token.starts_with(KEY_PREFIX));
        assert!(!token.contains("super-secret"));
        assert_eq!(
            store.resolve(&token).unwrap().as_deref(),
            Some("super-secret")
        );
        assert_eq!(store.resolve("plain").unwrap().as_deref(), Some("plain"));
        assert!(store.resolve("qdrant-key-redacted:999999").is_err());
        // Setting the same key again reuses the token instead of growing the registry.
        assert_eq!(store.redact("super-secret", MAX_KEYS).unwrap(), token);
        // Re-setting the opaque token is a no-op.
        assert_eq!(store.redact(&token, MAX_KEYS).unwrap(), token);
        // A different key gets a different token.
        let other = store.redact("another-secret", MAX_KEYS).unwrap();
        assert_ne!(other, token);
        assert_eq!(
            store.resolve(&other).unwrap().as_deref(),
            Some("another-secret")
        );
        assert_eq!(store.redact("", MAX_KEYS).unwrap(), "");
        assert_eq!(store.resolve("").unwrap(), None);
    }

    #[test]
    fn keys_with_reserved_prefix_stay_literal() {
        let mut store = KeyStore::default();
        let literal = "qdrant-key-redacted:999";
        let token = store.redact(literal, MAX_KEYS).unwrap();
        assert_eq!(store.resolve(&token).unwrap().as_deref(), Some(literal));
        // Re-setting the literal key still resolves to the literal key.
        let again = store.redact(literal, MAX_KEYS).unwrap();
        assert_eq!(store.resolve(&again).unwrap().as_deref(), Some(literal));
    }

    #[test]
    fn key_registry_is_bounded() {
        let mut store = KeyStore::default();
        assert!(store.redact("key-1", 2).is_ok());
        assert!(store.redact("key-2", 2).is_ok());
        let error = store.redact("key-3", 2).unwrap_err();
        assert!(error.contains("limit 2"), "{error}");
        // Existing keys still resolve and can be reused.
        assert!(store.redact("key-1", 2).is_ok());
        assert!(store.redact("key-2", 2).is_ok());
    }

    #[test]
    fn global_key_registry_is_thread_safe() {
        let mut handles = Vec::new();
        for index in 0..8 {
            handles.push(std::thread::spawn(move || {
                let key = format!("thread-secret-{index}");
                let token = redact_key(&key).unwrap();
                let again = redact_key(&key).unwrap();
                assert_eq!(token, again);
                assert_eq!(resolve_key(&token).unwrap().as_deref(), Some(key.as_str()));
                token
            }));
        }
        let tokens: std::collections::HashSet<String> = handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect();
        assert_eq!(tokens.len(), 8);
    }

    #[test]
    fn endpoint_debug_redacts_api_key() {
        let endpoint = Endpoint {
            url: "http://localhost:6334".to_string(),
            api_key: Some("super-secret".to_string()),
            timeout_secs: 30,
            ca_cert_path: None,
            proxy: None,
            max_points: 0,
            deadline_ms: 0,
            max_request_bytes: 0,
            max_response_bytes: 0,
            max_concurrent_calls: 0,
        };
        let debug = format!("{endpoint:?}");
        assert!(!debug.contains("super-secret"), "{debug}");
        assert!(debug.contains("<redacted>"), "{debug}");
    }

    #[test]
    fn ca_bundle_must_be_readable_pem() {
        let dir = std::env::temp_dir().join(format!("qdrant-ca-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let missing = dir.join("missing.pem");
        assert!(validate_ca_bundle(missing.to_str().unwrap()).is_err());

        let garbage = dir.join("garbage.pem");
        std::fs::write(&garbage, b"not a certificate").unwrap();
        let error = validate_ca_bundle(garbage.to_str().unwrap()).unwrap_err();
        assert!(error.contains("PEM CERTIFICATE"), "{error}");

        let valid = dir.join("valid.pem");
        std::fs::write(
            &valid,
            r#"-----BEGIN CERTIFICATE-----
MIIDEzCCAfugAwIBAgIUJMM1HpBubMskHjoEW4rHzbG358owDQYJKoZIhvcNAQEL
BQAwGTEXMBUGA1UEAwwOcWRyYW50LXRlc3QtY2EwHhcNMjYxMjE3MTA0NjMzWhcN
MjYxMjE4MTA0NjMzWjAZMRcwFQYDVQQDDA5xZHJhbnQtdGVzdC1jYTCCASIwDQYJ
KoZIhvcNAQEBBQADggEPADCCAQoCggEBALV4D7p+uGY9nbBO/4ERzPNp7LHt8Ofl
DNHaVlQoMEYrAYpEHlJWtye2xU3Z2ej7rUSWNLLKJP29SNm97pu2XwUwmzfmJvte
qQj02pdGOQBnmUB6g7DrfixXO5LStEM6+h94jcFwJghuE8v1HLJlUVO4PrXQ98JD
ZAdWzG029N3SXqGz+2VS0Eap9Do5jztjmiMUF21KDV/G5KDFNATa/ChqwbIFDuAb
bXkHwZcRIlezcY527e0HApsFp88/AB29wAZmGBO3h9el5qoIYFSvBabWIqu0qZxD
vV7tO+Kx0QUt3Vzhb0fnxEb1UlTXMuR/7GVZK3qyT2BDPzgz/ePZ5c8CAwEAAaNT
MFEwHQYDVR0OBBYEFLWXLIju5y6io97fqBEFH4j3cPYQMB8GA1UdIwQYMBaAFLWX
LIju5y6io97fqBEFH4j3cPYQMA8GA1UdEwEB/wQFMAMBAf8wDQYJKoZIhvcNAQEL
BQADggEBAF75KmKVSHM6BFQsigAjErB+mX2HFzg/W/0G37nkYBTJAmqO8H62f8IJ
6cDp4jn1zX/bKUbelDuKsKhim+uOw81cvzPv/YEaRMQLuSJjSMKJo4LDez2mz58g
rnji1eHvmWvRLXoaLEB/nekpbQ8Uex2I7y3/EX5XEVctSJdEUiXXjURgLgxC6oWK
5Dx+q5fzjgbfsJI7xbatDoIi6DwPpZXs0N5zg3lzJBV57NH4yuqBeYFyXNx42beQ
pspCB5r8/o0mdhDBlQnuTuhdVxFGBXimDajmmKKmiOcWQPTVLgscf8P26zfPCHIr
waQbCRCmXlrrMWbDUktUmKyRSRHnjik=
-----END CERTIFICATE-----
"#,
        )
        .unwrap();
        assert!(validate_ca_bundle(valid.to_str().unwrap()).is_ok());

        let fake_der = dir.join("fake-der.pem");
        std::fs::write(
            &fake_der,
            b"-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n",
        )
        .unwrap();
        let error = validate_ca_bundle(fake_der.to_str().unwrap()).unwrap_err();
        assert!(error.contains("invalid certificate"), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

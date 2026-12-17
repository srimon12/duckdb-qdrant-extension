//! Tokio runtime and a small cache of Qdrant gRPC clients.
//!
//! Each distinct url, api key, timeout, TLS CA, and proxy keeps its own client.
//! Session settings are read at bind time, so two DuckDB sessions can use two
//! servers. The tonic channel is built here so a custom CA bundle and an
//! HTTP CONNECT proxy work without patching `qdrant-client`.

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock};
use std::task::{Context as TaskContext, Poll};
use std::time::{Duration, Instant};

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use qdrant_client::qdrant::collections_client::CollectionsClient;
use qdrant_client::qdrant::points_client::PointsClient;
use qdrant_client::qdrant::{
    GetCollectionInfoRequest, GetCollectionInfoResponse, ListCollectionsRequest,
    ListCollectionsResponse, PointsOperationResponse, QueryBatchPoints, QueryBatchResponse,
    QueryPoints, QueryResponse, ScrollPoints, ScrollResponse, UpsertPoints,
};
use tonic::metadata::MetadataValue;
use tonic::service::Interceptor;
use tonic::transport::{Certificate, Channel, ClientTlsConfig, Endpoint as TonicEndpoint, Uri};
use tonic::{Request, Status, codegen::InterceptedService};
use tower_service::Service;

use crate::error::{CallError, explain, is_transient};

const CACHE_LIMIT: usize = 8;

static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
static CLIENTS: Mutex<Option<HashMap<Endpoint, Client>>> = Mutex::new(None);

#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Endpoint {
    pub url: String,
    pub api_key: Option<String>,
    pub timeout_secs: u64,
    pub ca_cert_path: Option<String>,
    pub proxy: Option<String>,
    pub max_points: u64,
    pub deadline_ms: u64,
    pub max_request_bytes: u64,
    pub max_response_bytes: u64,
    pub max_concurrent_calls: u64,
}

fn runtime() -> &'static tokio::runtime::Runtime {
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .thread_name("qdrant")
            .build()
            .expect("failed to start the qdrant tokio runtime")
    })
}

pub fn block_on<F, T>(future: F) -> T
where
    F: Future<Output = T>,
{
    runtime().block_on(future)
}

#[derive(Clone)]
pub struct Client {
    channel: Channel,
    api_key: Option<String>,
    max_request_bytes: usize,
    max_response_bytes: usize,
}

impl Client {
    fn auth(&self) -> Auth {
        Auth {
            api_key: self.api_key.clone(),
        }
    }

    fn points(&self) -> PointsClient<InterceptedService<Channel, Auth>> {
        PointsClient::new(InterceptedService::new(self.channel.clone(), self.auth()))
            .max_decoding_message_size(self.max_response_bytes)
            .max_encoding_message_size(self.max_request_bytes)
    }

    fn collections(&self) -> CollectionsClient<InterceptedService<Channel, Auth>> {
        CollectionsClient::new(InterceptedService::new(self.channel.clone(), self.auth()))
            .max_decoding_message_size(self.max_response_bytes)
            .max_encoding_message_size(self.max_request_bytes)
    }

    fn check_request<M: prost::Message>(&self, request: &M) -> Result<(), Status> {
        check_request_size(request, self.max_request_bytes)
    }

    pub async fn query(&self, request: QueryPoints) -> Result<QueryResponse, Status> {
        self.check_request(&request)?;
        self.points()
            .query(request)
            .await
            .map(|response| response.into_inner())
    }

    pub async fn query_batch(
        &self,
        request: QueryBatchPoints,
    ) -> Result<QueryBatchResponse, Status> {
        self.check_request(&request)?;
        self.points()
            .query_batch(request)
            .await
            .map(|response| response.into_inner())
    }

    pub async fn scroll(&self, request: ScrollPoints) -> Result<ScrollResponse, Status> {
        self.check_request(&request)?;
        self.points()
            .scroll(request)
            .await
            .map(|response| response.into_inner())
    }

    pub async fn upsert_points(
        &self,
        request: UpsertPoints,
    ) -> Result<PointsOperationResponse, Status> {
        self.check_request(&request)?;
        self.points()
            .upsert(request)
            .await
            .map(|response| response.into_inner())
    }

    pub async fn list_collections(&self) -> Result<ListCollectionsResponse, Status> {
        let request = ListCollectionsRequest {};
        self.check_request(&request)?;
        self.collections()
            .list(request)
            .await
            .map(|response| response.into_inner())
    }

    pub async fn collection_info(&self, name: String) -> Result<GetCollectionInfoResponse, Status> {
        let request = GetCollectionInfoRequest {
            collection_name: name,
        };
        self.check_request(&request)?;
        self.collections()
            .get(request)
            .await
            .map(|response| response.into_inner())
    }
}

#[derive(Clone)]
struct Auth {
    api_key: Option<String>,
}

impl Interceptor for Auth {
    fn call(&mut self, mut req: Request<()>) -> Result<Request<()>, Status> {
        if let Some(key) = &self.api_key {
            // Never put the key in the status text.
            let value = MetadataValue::try_from(key.as_str())
                .map_err(|_| Status::invalid_argument("malformed qdrant api key"))?;
            req.metadata_mut().insert("api-key", value);
        }
        Ok(req)
    }
}

pub fn client(endpoint: &Endpoint) -> Result<Client, CallError> {
    // A poisoned lock must not abort the DuckDB process.
    let mut guard = CLIENTS
        .lock()
        .map_err(|_| CallError::other("qdrant client lock poisoned"))?;
    let cache = guard.get_or_insert_with(HashMap::new);
    if let Some(existing) = cache.get(endpoint) {
        return Ok(existing.clone());
    }
    if cache.len() >= CACHE_LIMIT
        && let Some(stale) = cache.keys().next().cloned()
    {
        cache.remove(&stale);
    }
    let built = build_client(endpoint)?;
    cache.insert(endpoint.clone(), built.clone());
    Ok(built)
}

impl fmt::Debug for Endpoint {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Endpoint")
            .field("url", &self.url)
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .field("timeout_secs", &self.timeout_secs)
            .field("ca_cert_path", &self.ca_cert_path)
            .field("proxy", &self.proxy)
            .field("max_points", &self.max_points)
            .field("deadline_ms", &self.deadline_ms)
            .field("max_request_bytes", &self.max_request_bytes)
            .field("max_response_bytes", &self.max_response_bytes)
            .field("max_concurrent_calls", &self.max_concurrent_calls)
            .finish()
    }
}

/// Reject an encoded request above the configured byte budget before it reaches
/// the transport, so a failed encode does not surface as an opaque h2 error.
fn check_request_size<M: prost::Message>(request: &M, limit: usize) -> Result<(), Status> {
    if limit != 0 && limit != usize::MAX {
        let size = request.encoded_len();
        if size > limit {
            return Err(Status::out_of_range(format!(
                "Error, encoded message length too large: found {size} bytes, the limit is: {limit} bytes"
            )));
        }
    }
    Ok(())
}

/// Turn a configured byte budget into a tonic message limit. 0 disables the cap.
pub(crate) fn message_limit(value: u64) -> usize {
    if value == 0 {
        usize::MAX
    } else {
        usize::try_from(value).unwrap_or(usize::MAX)
    }
}

fn build_client(endpoint: &Endpoint) -> Result<Client, CallError> {
    let uri: Uri = endpoint
        .url
        .parse()
        .map_err(|err| CallError::other(format!("invalid qdrant url {}: {err}", endpoint.url)))?;
    let timeout = Duration::from_secs(endpoint.timeout_secs);
    let mut builder = TonicEndpoint::from(uri.clone())
        .timeout(timeout)
        .connect_timeout(timeout)
        .keep_alive_while_idle(true);
    if uri.scheme_str() == Some("https") {
        let mut tls = ClientTlsConfig::new().with_native_roots();
        if let Some(path) = &endpoint.ca_cert_path {
            let pem = std::fs::read(path).map_err(|err| {
                CallError::other(format!("cannot read qdrant_ca_cert_path {path}: {err}"))
            })?;
            tls = tls.ca_certificate(Certificate::from_pem(pem));
        }
        builder = builder
            .tls_config(tls)
            .map_err(|err| CallError::other(format!("qdrant TLS config failed: {err}")))?;
    }
    // Tonic's lazy channel builder spawns through hyper's Tokio executor, so it
    // needs a Tokio runtime context even before the first request.
    let _guard = runtime().enter();
    let channel = if let Some(proxy) = &endpoint.proxy {
        let proxy = parse_proxy(proxy)?;
        builder.connect_with_connector_lazy(ProxyConnector { proxy })
    } else {
        builder.connect_lazy()
    };
    Ok(Client {
        channel,
        api_key: endpoint.api_key.clone(),
        max_request_bytes: message_limit(endpoint.max_request_bytes),
        max_response_bytes: message_limit(endpoint.max_response_bytes),
    })
}

fn parse_proxy(proxy: &str) -> Result<String, CallError> {
    let parsed = url::Url::parse(proxy)
        .map_err(|err| CallError::other(format!("invalid qdrant_proxy URL: {err}")))?;
    if parsed.scheme() != "http" {
        return Err(CallError::other(
            "qdrant_proxy must use the http:// scheme (HTTP CONNECT)",
        ));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(CallError::other(
            "qdrant_proxy credentials are not supported",
        ));
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| CallError::other("qdrant_proxy URL has no host"))?;
    let port = parsed.port().unwrap_or(80);
    if port == 0 {
        return Err(CallError::other("qdrant_proxy port must be nonzero"));
    }
    Ok(proxy_address(host, port))
}

fn proxy_address(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

/// Dial an HTTP CONNECT proxy for each gRPC connection. Tonic still performs
/// TLS on the returned stream when the endpoint URL uses https.
struct ProxyConnector {
    proxy: String,
}

impl Service<Uri> for ProxyConnector {
    type Response = hyper_util::rt::TokioIo<tokio::net::TcpStream>;
    type Error = std::io::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, _cx: &mut TaskContext<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, uri: Uri) -> Self::Future {
        let proxy = self.proxy.clone();
        Box::pin(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let host = uri.host().ok_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::InvalidInput, "target URI has no host")
            })?;
            let port = uri.port_u16().unwrap_or_else(|| {
                if uri.scheme_str() == Some("https") {
                    443
                } else {
                    80
                }
            });
            let target = proxy_address(host, port);
            let mut stream = tokio::net::TcpStream::connect(&proxy).await?;
            let request = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n");
            stream.write_all(request.as_bytes()).await?;
            let mut head = Vec::with_capacity(128);
            while !head.ends_with(b"\r\n\r\n") {
                let mut byte = [0u8; 1];
                stream.read_exact(&mut byte).await?;
                head.push(byte[0]);
                if head.len() > 8192 {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "proxy response headers are too large",
                    ));
                }
            }
            let head = String::from_utf8_lossy(&head);
            let status = head.lines().next().unwrap_or_default();
            let status_code = status.split_whitespace().nth(1).unwrap_or_default();
            if status_code != "200" {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::ConnectionAborted,
                    format!("qdrant proxy CONNECT failed: {status}"),
                ));
            }
            Ok(hyper_util::rt::TokioIo::new(stream))
        })
    }
}

/// Reject a request whose row limit exceeds the configured point budget.
pub fn enforce_budget(endpoint: &Endpoint, limit: u64) -> Result<(), String> {
    if endpoint.max_points > 0 && limit > endpoint.max_points {
        return Err(format!(
            "limit {limit} is above qdrant_max_points ({})",
            endpoint.max_points
        ));
    }
    Ok(())
}

/// Start an overall wall-clock deadline for a paged call, when configured.
pub fn deadline(endpoint: &Endpoint) -> Option<Instant> {
    (endpoint.deadline_ms > 0).then(|| Instant::now() + Duration::from_millis(endpoint.deadline_ms))
}

/// Fail the call when its overall deadline has passed.
pub fn check_deadline(deadline: Option<Instant>) -> Result<(), String> {
    if deadline.is_some_and(|at| Instant::now() >= at) {
        return Err("qdrant call exceeded qdrant_deadline_ms".to_string());
    }
    Ok(())
}

static CONCURRENCY: OnceLock<Mutex<HashMap<u64, Arc<Semaphore>>>> = OnceLock::new();

fn semaphore_for(limit: u64) -> Arc<Semaphore> {
    let mut map = CONCURRENCY
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    map.entry(limit)
        .or_insert_with(|| {
            let permits = usize::try_from(limit)
                .unwrap_or(Semaphore::MAX_PERMITS)
                .min(Semaphore::MAX_PERMITS);
            Arc::new(Semaphore::new(permits))
        })
        .clone()
}

async fn acquire_slot(
    limit: u64,
    deadline_at: Option<Instant>,
) -> Result<Option<OwnedSemaphorePermit>, CallError> {
    if limit == 0 {
        return Ok(None);
    }
    let semaphore = semaphore_for(limit);
    let acquire = semaphore.acquire_owned();
    match deadline_at {
        Some(at) => {
            let now = Instant::now();
            if now >= at {
                return Err(CallError::other("qdrant call exceeded qdrant_deadline_ms"));
            }
            match tokio::time::timeout(at - now, acquire).await {
                Ok(Ok(permit)) => Ok(Some(permit)),
                Ok(Err(_)) => Err(CallError::other("qdrant concurrency limiter closed")),
                Err(_) => Err(CallError::other("qdrant call exceeded qdrant_deadline_ms")),
            }
        }
        None => acquire
            .await
            .map(Some)
            .map_err(|_| CallError::other("qdrant concurrency limiter closed")),
    }
}

/// Run a Qdrant call up to three times when the failure is a transient gRPC status.
/// When a deadline is set, it bounds the whole retry loop, slot wait, and each in-flight RPC.
/// A nonzero concurrency limit caps in-flight RPCs process-wide for that limit value.
pub fn retry<T, F, Fut>(
    deadline_at: Option<Instant>,
    max_concurrent_calls: u64,
    mut operation: F,
) -> Result<T, CallError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, Status>>,
{
    block_on(async move {
        let mut delay = Duration::from_millis(50);
        let mut attempt = 0;
        loop {
            let _permit = acquire_slot(max_concurrent_calls, deadline_at).await?;
            let remaining = match deadline_at {
                Some(at) => {
                    let now = Instant::now();
                    if now >= at {
                        return Err(CallError::other("qdrant call exceeded qdrant_deadline_ms"));
                    }
                    Some(at - now)
                }
                None => None,
            };
            let outcome = match remaining {
                Some(limit) => match tokio::time::timeout(limit, operation()).await {
                    Ok(result) => result,
                    Err(_) => {
                        return Err(CallError::other("qdrant call exceeded qdrant_deadline_ms"));
                    }
                },
                None => operation().await,
            };
            drop(_permit);
            match outcome {
                Ok(value) => return Ok(value),
                Err(status) if is_transient(&status) && attempt < 2 => {
                    attempt += 1;
                    if let Some(at) = deadline_at
                        && Instant::now() + delay >= at
                    {
                        return Err(CallError::other("qdrant call exceeded qdrant_deadline_ms"));
                    }
                    tokio::time::sleep(delay).await;
                    delay *= 2;
                }
                Err(status) => return Err(explain(status)),
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::thread;

    fn test_endpoint() -> Endpoint {
        Endpoint {
            url: "http://localhost:6334".to_string(),
            api_key: None,
            timeout_secs: 30,
            ca_cert_path: None,
            proxy: None,
            max_points: 0,
            deadline_ms: 0,
            max_request_bytes: 0,
            max_response_bytes: 0,
            max_concurrent_calls: 0,
        }
    }

    #[test]
    fn message_limit_zero_disables_cap() {
        assert_eq!(message_limit(0), usize::MAX);
        assert_eq!(message_limit(1024), 1024);
    }

    #[test]
    fn request_size_budget_reports_clear_error() {
        let request = qdrant_client::qdrant::QueryPointsBuilder::new("articles")
            .query(vec![1.0_f32, 2.0])
            .build();
        let error =
            check_request_size(&request, 8).expect_err("oversized request must be rejected");
        assert_eq!(error.code(), tonic::Code::OutOfRange);
        assert!(error.message().contains("encoded message length too large"));
        let error = crate::error::explain(error);
        assert!(error.to_string().contains("qdrant_max_request_bytes"));
        assert!(check_request_size(&request, 0).is_ok());
        assert!(check_request_size(&request, usize::MAX).is_ok());
    }

    #[test]
    fn retry_enforces_overall_deadline() {
        let started = Instant::now();
        let result = retry(
            Some(Instant::now() + Duration::from_millis(40)),
            0,
            || async {
                tokio::time::sleep(Duration::from_secs(2)).await;
                Err::<(), Status>(Status::unavailable("slow"))
            },
        );
        let error = result.expect_err("deadline must fail the call");
        assert!(error.to_string().contains("qdrant_deadline_ms"), "{error}");
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "deadline was not enforced promptly: {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn retry_does_not_start_after_expired_deadline() {
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let result = retry(Some(Instant::now() - Duration::from_millis(1)), 0, || {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            async { Ok::<(), Status>(()) }
        });
        assert!(result.is_err());
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[test]
    fn retry_retries_transient_status_then_succeeds() {
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let result = retry(None, 0, || {
            let call = calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            async move {
                if call == 0 {
                    Err(Status::unavailable("try again"))
                } else {
                    Ok(42)
                }
            }
        });
        assert_eq!(result.unwrap(), 42);
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
    }

    #[test]
    fn concurrency_limiter_caps_in_flight_calls() {
        block_on(async {
            let permit = acquire_slot(1, None).await.unwrap();
            assert!(permit.is_some());
            let waiter = tokio::spawn(async move { acquire_slot(1, None).await });
            tokio::time::sleep(Duration::from_millis(30)).await;
            assert!(
                !waiter.is_finished(),
                "second call must wait while the only slot is held"
            );
            drop(permit);
            let acquired = tokio::time::timeout(Duration::from_secs(1), waiter)
                .await
                .expect("waiting call should get the slot")
                .expect("waiter task panicked")
                .unwrap();
            assert!(acquired.is_some());
        });
    }

    #[test]
    fn concurrency_slot_wait_respects_deadline() {
        block_on(async {
            let mut held = Vec::new();
            for _ in 0..7 {
                held.push(acquire_slot(7, None).await.unwrap());
            }
            let result = acquire_slot(7, Some(Instant::now() + Duration::from_millis(30))).await;
            let error = match result {
                Err(error) => error,
                Ok(_) => panic!("slot wait must time out at the deadline"),
            };
            assert!(error.to_string().contains("qdrant_deadline_ms"), "{error}");
        });
    }

    #[test]
    fn budget_rejects_limit_above_max_points() {
        let mut endpoint = test_endpoint();
        endpoint.max_points = 100;
        assert!(enforce_budget(&endpoint, 100).is_ok());
        assert!(enforce_budget(&endpoint, 101).is_err());
        endpoint.max_points = 0;
        assert!(enforce_budget(&endpoint, u64::MAX).is_ok());
    }

    fn spawn_proxy(
        response: &'static str,
    ) -> (u16, mpsc::Receiver<String>, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (sender, receiver) = mpsc::channel();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut byte = [0u8; 1];
            while !request.ends_with(b"\r\n\r\n") {
                match stream.read(&mut byte) {
                    Ok(1) => request.push(byte[0]),
                    _ => break,
                }
            }
            let _ = sender.send(String::from_utf8_lossy(&request).to_string());
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
            thread::sleep(Duration::from_millis(20));
        });
        (port, receiver, handle)
    }

    #[test]
    fn proxy_connector_sends_connect_and_accepts_200() {
        let (port, receiver, handle) = spawn_proxy("HTTP/1.1 200 Connection established\r\n\r\n");
        let mut connector = ProxyConnector {
            proxy: format!("127.0.0.1:{port}"),
        };
        let uri: Uri = "http://127.0.0.1:6334".parse().unwrap();
        let result = block_on(connector.call(uri));
        assert!(result.is_ok(), "proxy connect failed: {:?}", result.err());
        let request = receiver.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(
            request.starts_with("CONNECT 127.0.0.1:6334 HTTP/1.1\r\n"),
            "{request}"
        );
        assert!(request.contains("Host: 127.0.0.1:6334"), "{request}");
        handle.join().unwrap();
    }

    #[test]
    fn proxy_connector_rejects_non_200_connect() {
        let (port, receiver, handle) = spawn_proxy("HTTP/1.1 403 Forbidden\r\n\r\n");
        let mut connector = ProxyConnector {
            proxy: format!("127.0.0.1:{port}"),
        };
        let uri: Uri = "http://127.0.0.1:6334".parse().unwrap();
        let result = block_on(connector.call(uri));
        let error = match result {
            Err(error) => error,
            Ok(_) => panic!("403 CONNECT must fail"),
        };
        assert!(error.to_string().contains("CONNECT failed"), "{error}");
        assert!(receiver.recv_timeout(Duration::from_secs(2)).is_ok());
        handle.join().unwrap();
    }
}

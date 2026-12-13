// SPDX-License-Identifier: Apache-2.0

//! End-to-end Streamable HTTP transport tests with a real rmcp client.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::time::Duration;

use axum::http::{HeaderName, HeaderValue, header::ORIGIN};
use lauterbach_trace32_mcp::config::{Config, Protocol};
use lauterbach_trace32_mcp::mcp::T32Server;
use lauterbach_trace32_mcp::mcp::http::serve_http_on;
use lauterbach_trace32_mcp::tools::policy::ExecutionPolicy;
use rmcp::ServiceExt;
use rmcp::model::ClientConfig;
use rmcp::transport::streamable_http_client::{
    StreamableHttpClientTransport, StreamableHttpClientTransportConfig,
};

fn config() -> Config {
    let dir = std::env::temp_dir().join(format!(
        "lauterbach-trace32-mcp-http-{}",
        std::process::id()
    ));
    Config {
        host: "127.0.0.1".to_owned(),
        port: 1,
        protocol: Protocol::Tcp,
        timeout: Duration::from_millis(50),
        execution_policy: ExecutionPolicy::Unrestricted,
        t32_dir: dir.join("t32"),
        hints: None,
        cache_dir: dir.join("cache"),
        skills: Vec::new(),
        verbose: 0,
        bind: None,
        token: None,
        allow_origins: Vec::new(),
    }
}

async fn spawn_server(token: Option<&str>, origins: &[&str]) -> (SocketAddr, String) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = T32Server::new(config());
    tokio::spawn(serve_http_on(
        listener,
        server,
        token.map(str::to_owned),
        origins.iter().map(|origin| (*origin).to_owned()).collect(),
    ));
    (address, format!("http://{address}/mcp"))
}

fn http_client(uri: String, token: Option<&str>) -> StreamableHttpClientTransport<reqwest::Client> {
    let mut config = StreamableHttpClientTransportConfig::with_uri(uri);
    if let Some(token) = token {
        config = config.auth_header(token);
    }
    StreamableHttpClientTransport::with_client(reqwest::Client::new(), config)
}

fn origin_headers(origin: &str) -> HashMap<HeaderName, HeaderValue> {
    let mut headers = HashMap::new();
    headers.insert(
        ORIGIN,
        HeaderValue::from_str(origin).expect("origin header"),
    );
    headers
}

#[tokio::test]
async fn http_initialize_requires_the_configured_token() {
    let (_, uri) = spawn_server(Some("test-token-0123456789"), &[]).await;

    let missing = ClientConfig::default()
        .serve(http_client(uri.clone(), None))
        .await;
    assert!(missing.is_err(), "missing token must fail at initialize");

    let wrong = ClientConfig::default()
        .serve(http_client(uri.clone(), Some("wrong-token")))
        .await;
    assert!(wrong.is_err(), "wrong token must fail at initialize");

    let client = ClientConfig::default()
        .serve(http_client(uri, Some("test-token-0123456789")))
        .await
        .expect("correct token must initialize");
    let tools = client.list_tools(None).await.expect("list tools");
    assert_eq!(tools.tools.len(), 60);
    client.cancel().await.expect("cancel client");
}

#[tokio::test]
async fn http_origin_allowlist_rejects_every_present_origin() {
    let (_, uri) = spawn_server(None, &[]).await;
    // No Origin header: CLI clients pass.
    let client = ClientConfig::default()
        .serve(http_client(uri.clone(), None))
        .await
        .expect("origin-less client must initialize");
    client.cancel().await.expect("cancel client");

    // A present but non-allowlisted Origin is rejected.
    let evil = StreamableHttpClientTransport::with_client(
        reqwest::Client::new(),
        StreamableHttpClientTransportConfig::with_uri(uri.clone())
            .custom_headers(origin_headers("https://evil.example")),
    );
    let failed = ClientConfig::default().serve(evil).await;
    assert!(failed.is_err(), "non-allowlisted origin must fail");

    // Allowlisted origin passes.
    let (_, uri) = spawn_server(None, &["https://app.example"]).await;
    let allowed = StreamableHttpClientTransport::with_client(
        reqwest::Client::new(),
        StreamableHttpClientTransportConfig::with_uri(uri)
            .custom_headers(origin_headers("https://app.example")),
    );
    let client = ClientConfig::default()
        .serve(allowed)
        .await
        .expect("allowlisted origin must initialize");
    client.cancel().await.expect("cancel client");
}

#[tokio::test]
async fn binary_serves_http_when_bind_is_set() {
    use std::process::{Command, Stdio};

    // Reserve a loopback port, then release it for the binary.
    let probe = std::net::TcpListener::bind("127.0.0.1:0").expect("probe bind");
    let port = probe.local_addr().expect("probe addr").port();
    drop(probe);

    let mut child = Command::new(env!("CARGO_BIN_EXE_lauterbach-trace32-mcp"))
        .args(["--bind", &format!("127.0.0.1:{port}")])
        .env_remove("T32_BIND")
        .env_remove("T32_TOKEN")
        .env_remove("T32_ALLOW_ORIGINS")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn server binary");

    let uri = format!("http://127.0.0.1:{port}/mcp");
    let mut connected = None;
    for _ in 0..50 {
        if let Ok(client) = ClientConfig::default()
            .serve(http_client(uri.clone(), None))
            .await
        {
            connected = Some(client);
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let client = connected.unwrap_or_else(|| {
        let _ = child.kill();
        panic!("binary did not serve Streamable HTTP on {uri}");
    });

    let tools = client.list_tools(None).await.expect("list tools");
    assert_eq!(tools.tools.len(), 60);
    client.cancel().await.expect("cancel client");

    child.kill().expect("kill server binary");
    let _ = child.wait();
}

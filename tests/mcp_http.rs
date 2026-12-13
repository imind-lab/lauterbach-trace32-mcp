// SPDX-License-Identifier: Apache-2.0

//! HTTP transport helpers: bearer parsing and rmcp server config mapping.

use lauterbach_trace32_mcp::mcp::http::{bearer_authorized, server_config};

#[test]
fn bearer_authorization_requires_the_exact_bearer_token() {
    let token = "s3cret-token";
    assert!(bearer_authorized(Some("Bearer s3cret-token"), token));
    assert!(!bearer_authorized(None, token));
    assert!(!bearer_authorized(Some(""), token));
    assert!(!bearer_authorized(Some("Bearer wrong"), token));
    assert!(!bearer_authorized(Some("Basic s3cret-token"), token));
    assert!(!bearer_authorized(Some("s3cret-token"), token));
    assert!(!bearer_authorized(Some("Bearer s3cret-token "), token));
    assert!(!bearer_authorized(Some("bearer s3cret-token"), token));
    // Same prefix, different length.
    assert!(!bearer_authorized(Some("Bearer s3cret-toke"), token));
    assert!(!bearer_authorized(Some("Bearer s3cret-tokenx"), token));
}

#[test]
fn loopback_server_config_keeps_loopback_hosts() {
    let config = server_config("127.0.0.1:8123".parse().unwrap(), &[]);
    assert!(config.allowed_hosts.contains(&"127.0.0.1".to_owned()));
    assert!(config.allowed_hosts.contains(&"localhost".to_owned()));
    assert!(config.allowed_origins.is_empty());
}

#[test]
fn concrete_bind_address_is_an_allowed_host() {
    let config = server_config("192.0.2.10:8123".parse().unwrap(), &[]);
    assert!(config.allowed_hosts.contains(&"192.0.2.10".to_owned()));
}

#[test]
fn unspecified_bind_disables_host_validation() {
    let config = server_config("0.0.0.0:8123".parse().unwrap(), &[]);
    assert!(config.allowed_hosts.is_empty());
}

#[test]
fn allow_origins_are_forwarded() {
    let origins = vec!["https://app.example".to_owned()];
    let config = server_config("127.0.0.1:8123".parse().unwrap(), &origins);
    assert_eq!(config.allowed_origins, origins);
}

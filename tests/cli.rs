// SPDX-License-Identifier: Apache-2.0

//! CLI/environment precedence and defaults.

use std::time::Duration;

use clap::Parser;
use lauterbach_trace32_mcp::config::{Cli, Config, Protocol};
use lauterbach_trace32_mcp::tools::policy::ExecutionPolicy;

fn parse(args: &[&str]) -> Config {
    Config::from_iter(std::iter::once("lauterbach-trace32-mcp").chain(args.iter().copied()))
        .expect("arguments should parse")
}

#[test]
fn defaults_match_contract() {
    let c = parse(&[]);
    assert_eq!(c.host, "localhost");
    assert_eq!(c.port, 20000);
    assert_eq!(c.protocol, Protocol::Tcp);
    assert_eq!(c.timeout, Duration::from_secs(60));
    assert_eq!(c.t32_dir.to_string_lossy(), "~/t32");
    assert_eq!(c.hints, None);
    assert_eq!(
        c.cache_dir.to_string_lossy(),
        "~/.cache/lauterbach-trace32-mcp"
    );
    // The execution policy defaults to unrestricted so existing deployments
    // keep the full 62-tool surface.
    assert_eq!(c.execution_policy, ExecutionPolicy::Unrestricted);
    assert_eq!(c.bind, None);
    assert_eq!(c.token, None);
    assert!(c.allow_origins.is_empty());
    assert_eq!(c.verbose, 0);
}

#[test]
fn cli_overrides_and_repeat_verbose() {
    let c = parse(&[
        "-H",
        "10.0.0.5",
        "-p",
        "21000",
        "--protocol",
        "UDP",
        "--timeout",
        "5",
        "-vv",
    ]);
    assert_eq!(c.host, "10.0.0.5");
    assert_eq!(c.port, 21000);
    assert_eq!(c.protocol, Protocol::Udp);
    assert_eq!(c.timeout, Duration::from_secs(5));
    assert_eq!(c.verbose, 2);
}

#[test]
fn skills_are_repeatable_and_override_the_environment() {
    use std::path::PathBuf;
    let config = Config::from_iter(["lauterbach-trace32-mcp", "--skills", "a", "--skills", "b"])
        .expect("parse");
    assert_eq!(config.skills, vec![PathBuf::from("a"), PathBuf::from("b")]);
    let config = Config::resolve(
        Cli::try_parse_from(["lauterbach-trace32-mcp", "--skills", "c"]).expect("parse"),
        |name| (name == "T32_SKILLS").then(|| "a:b".to_owned()),
    )
    .expect("resolve");
    assert_eq!(config.skills, vec![PathBuf::from("c")]);

    // An empty CLI entry is dropped rather than configuring an empty root;
    // the CLI values still replace the environment.
    let config = Config::resolve(
        Cli::try_parse_from(["lauterbach-trace32-mcp", "--skills", ""]).expect("parse"),
        |name| (name == "T32_SKILLS").then(|| "a".to_owned()),
    )
    .expect("resolve");
    assert!(config.skills.is_empty());
    let config = Config::resolve(
        Cli::try_parse_from(["lauterbach-trace32-mcp", "--skills", "", "--skills", "c"])
            .expect("parse"),
        |name| (name == "T32_SKILLS").then(|| "a".to_owned()),
    )
    .expect("resolve");
    assert_eq!(config.skills, vec![PathBuf::from("c")]);
}

#[test]
fn skill_environment_is_split_and_empty_entries_are_dropped() {
    use std::path::PathBuf;

    let joined = std::env::join_paths([PathBuf::from("a"), PathBuf::from(""), PathBuf::from("b")])
        .expect("join paths");
    let joined = joined.to_string_lossy().into_owned();
    let cli = Cli::try_parse_from(["lauterbach-trace32-mcp"]).expect("parse");
    let config = Config::resolve(cli, |name| (name == "T32_SKILLS").then(|| joined.clone()))
        .expect("resolve");
    assert_eq!(config.skills, vec![PathBuf::from("a"), PathBuf::from("b")]);

    let cli = Cli::try_parse_from(["lauterbach-trace32-mcp"]).expect("parse");
    let config =
        Config::resolve(cli, |name| (name == "T32_SKILLS").then(String::new)).expect("resolve");
    assert!(
        config.skills.is_empty(),
        "an empty value configures no roots"
    );

    let cli = Cli::try_parse_from(["lauterbach-trace32-mcp"]).expect("parse");
    let config = Config::resolve(cli, |_| None).expect("resolve");
    assert!(config.skills.is_empty(), "the default is no roots");
}

#[test]
fn invalid_values_are_errors() {
    for args in [
        vec!["--protocol", "SCTP"],
        vec!["-p", "not-a-port"],
        vec!["--timeout", "abc"],
    ] {
        assert!(Config::from_iter(std::iter::once("lauterbach-trace32-mcp").chain(args)).is_err());
    }
}

#[test]
fn port_zero_is_rejected_from_cli_and_environment() {
    // Port 0 is a sentinel, never a Remote API endpoint: startup must fail
    // instead of autoconnecting to port 0 forever, matching every other port
    // selector (`--instance`, `connect` `port`, per-call `instance`).
    assert!(Config::from_iter(["lauterbach-trace32-mcp", "--port", "0"]).is_err());
    assert!(Config::from_iter(["lauterbach-trace32-mcp", "-p", "0"]).is_err());

    let cli =
        lauterbach_trace32_mcp::config::Cli::try_parse_from(["lauterbach-trace32-mcp"]).unwrap();
    assert!(
        Config::resolve(cli, |name| {
            (name == "T32_PORT").then(|| "0".to_string())
        })
        .is_err()
    );
}

#[test]
fn environment_is_used_only_when_cli_is_absent() {
    let cli = lauterbach_trace32_mcp::config::Cli::try_parse_from([
        "lauterbach-trace32-mcp",
        "--host",
        "cli-host",
    ])
    .unwrap();
    let env = |name: &str| match name {
        "T32_HOST" => Some("env-host".to_string()),
        "T32_PORT" => Some("23000".to_string()),
        "T32_PROTOCOL" => Some("UDP".to_string()),
        "T32_TIMEOUT" => Some("7".to_string()),
        "T32SYS" => Some("/opt/t32".to_string()),
        "T32_HINTS" => Some("/tmp/hints".to_string()),
        "T32_CACHE_DIR" => Some("/tmp/cache".to_string()),
        _ => None,
    };
    let c = Config::resolve(cli, env).unwrap();
    assert_eq!(c.host, "cli-host");
    assert_eq!(c.port, 23000);
    assert_eq!(c.protocol, Protocol::Udp);
    assert_eq!(c.timeout, Duration::from_secs(7));
    assert_eq!(c.t32_dir.to_string_lossy(), "/opt/t32");
    assert_eq!(c.hints.unwrap().to_string_lossy(), "/tmp/hints");
    assert_eq!(c.cache_dir.to_string_lossy(), "/tmp/cache");
}

#[test]
fn invalid_environment_values_are_errors() {
    let cli =
        lauterbach_trace32_mcp::config::Cli::try_parse_from(["lauterbach-trace32-mcp"]).unwrap();
    assert!(
        Config::resolve(cli.clone(), |name| {
            (name == "T32_PORT").then(|| "nope".to_string())
        })
        .is_err()
    );
    assert!(
        Config::resolve(cli, |name| {
            (name == "T32_PROTOCOL").then(|| "SCTP".to_string())
        })
        .is_err()
    );
}

#[test]
fn instance_ports_default_to_empty() {
    assert!(parse(&[]).instances.is_empty());
}

#[test]
fn instance_ports_accept_repeats_and_drop_the_default_port() {
    let c = parse(&[
        "--port",
        "20000",
        "--instance",
        "20001",
        "--instance",
        "20000",
        "--instance",
        "20001",
    ]);
    assert_eq!(c.instances, vec![20001]);
}

#[test]
fn instance_ports_exclude_the_resolved_default_port() {
    // The port dropped from the extra list is the resolved default, which
    // `--port` can move away from 20000.
    let c = parse(&[
        "--port",
        "21000",
        "--instance",
        "21000",
        "--instance",
        "20000",
    ]);
    assert_eq!(c.instances, vec![20000]);
}

#[test]
fn instance_ports_read_the_environment_and_cli_wins() {
    let cli = Cli::try_parse_from(["lauterbach-trace32-mcp"]).expect("parse");
    let c = Config::resolve(cli, |name| {
        (name == "T32_INSTANCES").then(|| "20002, 20003".to_owned())
    })
    .expect("resolve");
    assert_eq!(c.instances, vec![20002, 20003]);

    let cli =
        Cli::try_parse_from(["lauterbach-trace32-mcp", "--instance", "20004"]).expect("parse");
    let c = Config::resolve(cli, |name| {
        (name == "T32_INSTANCES").then(|| "20002".to_owned())
    })
    .expect("resolve");
    assert_eq!(c.instances, vec![20004]);
}

#[test]
fn instance_ports_drop_empty_entries_and_keep_first_seen_order() {
    let cli = Cli::try_parse_from([
        "lauterbach-trace32-mcp",
        "--instance",
        "20003",
        "--instance",
        "  ",
        "--instance",
        "20001",
        "--instance",
        "20003",
    ])
    .expect("parse");
    let c = Config::resolve(cli, |_| None).expect("resolve");
    assert_eq!(c.instances, vec![20003, 20001]);

    let cli = Cli::try_parse_from(["lauterbach-trace32-mcp"]).expect("parse");
    let c = Config::resolve(cli, |name| {
        (name == "T32_INSTANCES").then(|| "20003,, 20001, 20003".to_owned())
    })
    .expect("resolve");
    assert_eq!(c.instances, vec![20003, 20001]);
}

#[test]
fn instance_zero_and_out_of_range_are_rejected() {
    assert!(Config::from_iter(["lauterbach-trace32-mcp", "--instance", "0"]).is_err());
    assert!(Config::from_iter(["lauterbach-trace32-mcp", "--instance", "70000"]).is_err());

    // The error names the option the value came from, never a generic clap
    // message, and echoes the offending value.
    let error = Config::from_iter(["lauterbach-trace32-mcp", "--instance", "0"])
        .expect_err("zero is not a valid port");
    assert_eq!(error.to_string(), "invalid value for --instance: 0");

    let cli = Cli::try_parse_from(["lauterbach-trace32-mcp"]).expect("parse");
    let error = Config::resolve(cli, |name| {
        (name == "T32_INSTANCES").then(|| "20002,nope".to_owned())
    })
    .expect_err("non-numeric environment entry");
    assert_eq!(error.to_string(), "invalid value for T32_INSTANCES: nope");
}

#[test]
fn extreme_timeouts_do_not_panic() {
    // Non-finite values fall back to the default; finite-but-absurd values
    // clamp to the one-hour upper bound instead of panicking or becoming a
    // multi-day wait.
    let c = parse(&["--timeout", "inf"]);
    assert_eq!(c.timeout, Duration::from_secs(60));
    let c = parse(&["--timeout", "1e300"]);
    assert_eq!(c.timeout, Duration::from_secs(3600));
}

#[test]
fn absurd_finite_timeouts_clamp_to_one_hour() {
    // A finite but absurd value must not become a multi-day read timeout:
    // every RCL exchange waits `timeout` before giving up.
    for raw in ["999999", "1e9"] {
        let c = parse(&["--timeout", raw]);
        assert_eq!(
            c.timeout,
            Duration::from_secs(3600),
            "--timeout {raw} must clamp to one hour"
        );
    }
}

#[test]
fn nan_timeout_falls_back_to_the_default() {
    // `f64::max(0.1)` returns 0.1 for NaN, which would silently shrink the
    // connection timeout far below the documented default.
    for raw in ["NaN", "nan"] {
        let c = parse(&["--timeout", raw]);
        assert_eq!(
            c.timeout,
            Duration::from_secs(60),
            "--timeout {raw} must fall back to the default"
        );
    }
    // `-inf` reaches the setter through clap's allow-negative path only when
    // spelled as `=-inf`; exercise the environment route for the other
    // non-finite value instead.
    let env = |name: &str| (name == "T32_TIMEOUT").then(|| "-inf".to_string());
    let cli = lauterbach_trace32_mcp::config::Cli::try_parse_from(["lauterbach-trace32-mcp"])
        .expect("cli parses");
    let c = Config::resolve(cli, env).expect("config resolves");
    assert_eq!(c.timeout, Duration::from_secs(60));

    let env = |name: &str| (name == "T32_TIMEOUT").then(|| "NaN".to_string());
    let cli = lauterbach_trace32_mcp::config::Cli::try_parse_from(["lauterbach-trace32-mcp"])
        .expect("cli parses");
    let c = Config::resolve(cli, env).expect("config resolves");
    assert_eq!(c.timeout, Duration::from_secs(60));
}

#[test]
fn http_defaults_are_off() {
    let c = parse(&[]);
    assert_eq!(c.bind, None);
    assert_eq!(c.token, None);
    assert!(c.allow_origins.is_empty());
}

#[test]
fn http_bind_accepts_loopback_without_security_options() {
    let c = parse(&["--bind", "127.0.0.1:8123"]);
    assert_eq!(c.bind, Some("127.0.0.1:8123".parse().unwrap()));
    assert_eq!(c.token, None);
    assert!(c.allow_origins.is_empty());
}

#[test]
fn non_loopback_bind_requires_token_and_allow_origin() {
    // One combined error names both requirements (and both environment
    // variables), whether neither or only one of them is configured.
    const COMBINED: &str = "binding a non-loopback address requires a non-empty \
                            --token (T32_TOKEN) and at least one --allow-origin \
                            (T32_ALLOW_ORIGINS)";

    let base = ["lauterbach-trace32-mcp", "--bind", "0.0.0.0:8123"];
    assert_eq!(
        Config::from_iter(base)
            .expect_err("missing token and origin")
            .to_string(),
        COMBINED
    );

    let only_token = [
        "lauterbach-trace32-mcp",
        "--bind",
        "0.0.0.0:8123",
        "--token",
        "secret",
    ];
    assert_eq!(
        Config::from_iter(only_token)
            .expect_err("missing origin")
            .to_string(),
        COMBINED
    );

    let only_origin = [
        "lauterbach-trace32-mcp",
        "--bind",
        "0.0.0.0:8123",
        "--allow-origin",
        "https://app.example",
    ];
    assert_eq!(
        Config::from_iter(only_origin)
            .expect_err("missing token")
            .to_string(),
        COMBINED
    );

    let complete = [
        "lauterbach-trace32-mcp",
        "--bind",
        "0.0.0.0:8123",
        "--token",
        "secret",
        "--allow-origin",
        "https://app.example",
    ];
    let c = Config::from_iter(complete).expect("complete non-loopback config");
    assert_eq!(c.token.as_deref(), Some("secret"));
    assert_eq!(c.allow_origins, vec!["https://app.example".to_owned()]);
}

#[test]
fn http_options_read_the_environment_and_cli_wins() {
    let cli = Cli::try_parse_from(["lauterbach-trace32-mcp"]).expect("parse");
    let c = Config::resolve(cli, |name| match name {
        "T32_BIND" => Some("127.0.0.1:9000".to_owned()),
        "T32_TOKEN" => Some("env-token".to_owned()),
        "T32_ALLOW_ORIGINS" => Some("https://a.example, https://b.example".to_owned()),
        _ => None,
    })
    .expect("resolve");
    assert_eq!(c.bind, Some("127.0.0.1:9000".parse().unwrap()));
    assert_eq!(c.token.as_deref(), Some("env-token"));
    assert_eq!(
        c.allow_origins,
        vec![
            "https://a.example".to_owned(),
            "https://b.example".to_owned()
        ]
    );

    let cli = Cli::try_parse_from([
        "lauterbach-trace32-mcp",
        "--bind",
        "127.0.0.1:9001",
        "--allow-origin",
        "https://cli.example",
    ])
    .expect("parse");
    let c = Config::resolve(cli, |name| match name {
        "T32_BIND" => Some("127.0.0.1:9000".to_owned()),
        "T32_ALLOW_ORIGINS" => Some("https://env.example".to_owned()),
        _ => None,
    })
    .expect("resolve");
    assert_eq!(c.bind, Some("127.0.0.1:9001".parse().unwrap()));
    assert_eq!(c.allow_origins, vec!["https://cli.example".to_owned()]);
}

#[test]
fn http_options_without_bind_are_rejected() {
    assert!(Config::from_iter(["lauterbach-trace32-mcp", "--token", "secret"]).is_err());
    assert!(
        Config::from_iter([
            "lauterbach-trace32-mcp",
            "--allow-origin",
            "https://app.example"
        ])
        .is_err()
    );
}

#[test]
fn a_whitespace_only_cli_token_is_rejected_instead_of_being_dropped() {
    // A CLI token that trims to nothing was still given: it must trigger
    // the HTTP-only gate instead of silently running stdio with no token.
    let error = Config::from_iter(["lauterbach-trace32-mcp", "--token", "   "])
        .expect_err("blank CLI token without --bind");
    assert_eq!(
        error.to_string(),
        "--token and --allow-origin require --bind (they only apply to the HTTP transport)"
    );

    // With a non-loopback bind it fails the non-empty-token gate instead.
    let error = Config::from_iter([
        "lauterbach-trace32-mcp",
        "--bind",
        "0.0.0.0:8123",
        "--token",
        "  ",
        "--allow-origin",
        "https://app.example",
    ])
    .expect_err("blank CLI token with a non-loopback bind");
    assert_eq!(
        error.to_string(),
        "binding a non-loopback address requires a non-empty --token (T32_TOKEN) and at least one \
         --allow-origin (T32_ALLOW_ORIGINS)"
    );
}

#[test]
fn allow_origin_entries_must_carry_a_scheme_and_host() {
    // rmcp parses each origin as a URL and silently drops entries without
    // a scheme, so a typo like `app.example` would pass startup and then
    // reject every real request; it must fail here, where the operator can
    // still see it.
    for bad in [
        "app.example",
        "https://host/path",
        "https://host?q=1",
        "https://host#fragment",
        "ftp://host",
        ":8443",
        "https://host:abc",
        "https://host:99999",
        "https://host:",
        "https://host:0",
        "https://host:443:*",
        "https://user@host",
        "https://[::1",
        "https://host name",
        "https://host\u{00e9}",
        "https://[zz::1]",
        "https://host:abc/path",
        "http://:8080",
    ] {
        let error = Config::from_iter([
            "lauterbach-trace32-mcp",
            "--bind",
            "0.0.0.0:8123",
            "--token",
            "secret",
            "--allow-origin",
            bad,
        ])
        .unwrap_err();
        assert!(
            error.to_string().contains(&format!("entry {bad:?}")),
            "origin {bad:?} should be named in the error: {error}"
        );
    }

    // A well-formed origin still resolves.
    let c = parse(&[
        "--bind",
        "0.0.0.0:8123",
        "--token",
        "secret",
        "--allow-origin",
        "https://app.example:8443",
    ]);
    assert_eq!(c.allow_origins, vec!["https://app.example:8443".to_owned()]);

    // Port wildcards and bracketed IPv6 literals stay valid: rmcp matches
    // 'host:*' against any port and parses bracketed literals natively.
    let c = parse(&[
        "--bind",
        "0.0.0.0:8123",
        "--token",
        "secret",
        "--allow-origin",
        "https://app.example:*",
        "--allow-origin",
        "http://[::1]:8080",
        "--allow-origin",
        "http://[::1]",
        // The scheme is matched ASCII-case-insensitively by rmcp's Uri parser.
        "--allow-origin",
        "HTTPS://Upper.Example:8443",
    ]);
    assert_eq!(
        c.allow_origins,
        vec![
            "https://app.example:*".to_owned(),
            "http://[::1]:8080".to_owned(),
            "http://[::1]".to_owned(),
            "HTTPS://Upper.Example:8443".to_owned(),
        ]
    );
}

#[test]
fn empty_allow_origin_without_bind_is_rejected_like_a_given_option() {
    // A CLI `--allow-origin ""` is still an explicitly provided HTTP-only
    // option; it must fail the no-bind gate instead of silently running stdio.
    let error = Config::from_iter(["lauterbach-trace32-mcp", "--allow-origin", ""])
        .expect_err("empty --allow-origin without --bind must fail");
    assert_eq!(
        error.to_string(),
        "--token and --allow-origin require --bind (they only apply to the HTTP transport)"
    );
}

#[test]
fn environment_values_are_trimmed_and_blank_means_absent() {
    // Environment values are trimmed uniformly (T32_INSTANCES always was):
    // `T32_PORT= 20001 ` configures port 20001 instead of failing to parse.
    let cli = Cli::try_parse_from(["lauterbach-trace32-mcp"]).expect("parse");
    let c = Config::resolve(cli, |name| match name {
        "T32_HOST" => Some(" 10.0.0.5 ".to_owned()),
        "T32_PORT" => Some(" 20001 ".to_owned()),
        "T32_PROTOCOL" => Some(" UDP ".to_owned()),
        "T32_TIMEOUT" => Some(" 12.5 ".to_owned()),
        _ => None,
    })
    .expect("resolve");
    assert_eq!(c.host, "10.0.0.5");
    assert_eq!(c.port, 20001);
    assert_eq!(c.protocol, Protocol::Udp);
    assert_eq!(c.timeout, Duration::from_secs_f64(12.5));

    // A whitespace-only value counts as absent: the default applies.
    let cli = Cli::try_parse_from(["lauterbach-trace32-mcp"]).expect("parse");
    let c = Config::resolve(cli, |name| match name {
        "T32_PORT" => Some("   ".to_owned()),
        _ => None,
    })
    .expect("resolve");
    assert_eq!(c.port, 20000);
}

#[test]
fn config_debug_redacts_the_token() {
    let c = parse(&["--bind", "127.0.0.1:8123", "--token", "top-secret"]);
    let text = format!("{c:?}");
    assert!(
        !text.contains("top-secret"),
        "token must not appear in Debug: {text}"
    );
    assert!(
        text.contains("<redacted>"),
        "Debug must mark the token redacted: {text}"
    );
}

#[test]
fn cli_debug_redacts_the_token() {
    let cli = Cli::try_parse_from([
        "lauterbach-trace32-mcp",
        "--bind",
        "127.0.0.1:8123",
        "--token",
        "top-secret",
    ])
    .expect("arguments should parse");
    let text = format!("{cli:?}");
    assert!(
        !text.contains("top-secret"),
        "token must not appear in Debug: {text}"
    );
    assert!(
        text.contains("<redacted>"),
        "Debug must mark the token redacted: {text}"
    );
}

#[test]
fn invalid_bind_and_empty_token_are_rejected() {
    assert!(Config::from_iter(["lauterbach-trace32-mcp", "--bind", "nope"]).is_err());
    assert!(
        Config::from_iter([
            "lauterbach-trace32-mcp",
            "--bind",
            "0.0.0.0:8123",
            "--token",
            "  ",
            "--allow-origin",
            "https://app.example"
        ])
        .is_err()
    );
}

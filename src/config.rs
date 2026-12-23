// SPDX-License-Identifier: Apache-2.0

//! Server configuration: command line, environment variables, defaults.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::str::FromStr;
use std::time::Duration;

use clap::{ArgAction, Parser};

use crate::tools::policy::ExecutionPolicy;

/// Transport used for the TRACE32 Remote API.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    Tcp,
    Udp,
}

impl FromStr for Protocol {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_ascii_uppercase().as_str() {
            "TCP" => Ok(Self::Tcp),
            "UDP" => Ok(Self::Udp),
            other => Err(format!(
                "unsupported protocol '{other}' (expected TCP or UDP)"
            )),
        }
    }
}

impl std::fmt::Display for Protocol {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Tcp => f.write_str("TCP"),
            Self::Udp => f.write_str("UDP"),
        }
    }
}

/// Raw command-line values. Every option is optional so that environment
/// variables and defaults can be applied deterministically by [`Config::resolve`].
#[derive(Clone, Parser)]
#[command(
    name = "lauterbach-trace32-mcp",
    version,
    about = "MCP server exposing Lauterbach TRACE32 debugger control as tools"
)]
pub struct Cli {
    /// Hostname or IP address of the TRACE32 host.
    #[arg(short = 'H', long, value_name = "HOST")]
    pub host: Option<String>,

    /// Remote API TCP/UDP port configured in TRACE32.
    #[arg(short, long, value_name = "PORT")]
    pub port: Option<u16>,

    /// Additional TRACE32 instance Remote API port (repeatable).
    ///
    /// Kept as strings so invalid values surface as [`ConfigError::Env`]
    /// naming `--instance`, not as a generic clap parse error.
    #[arg(long = "instance", value_name = "PORT")]
    pub instances: Vec<String>,

    /// Transport protocol (TCP or UDP).
    #[arg(long, value_parser = ["TCP", "UDP"], value_name = "PROTOCOL")]
    pub protocol: Option<String>,

    /// Connection timeout in seconds.
    #[arg(long, value_name = "SECONDS")]
    pub timeout: Option<f64>,

    /// Tool availability policy (unrestricted, readonly, strict).
    #[arg(long, value_name = "POLICY")]
    pub execution_policy: Option<String>,

    /// TRACE32 installation directory (contains pdf/ and *.per files).
    #[arg(long, value_name = "DIR")]
    pub t32_dir: Option<String>,

    /// Hints file or directory appended to the server instructions.
    #[arg(long, value_name = "PATH")]
    pub hints: Option<String>,

    /// Directory for PDF-to-text extraction cache.
    #[arg(long, value_name = "DIR")]
    pub cache_dir: Option<String>,

    /// Skill directory searched for `SKILL.md` definitions (repeatable).
    #[arg(long, value_name = "DIR", value_parser = parse_skill_path)]
    pub skills: Vec<PathBuf>,

    /// Bind address (`IP:PORT`) for the Streamable HTTP transport; omit for stdio.
    #[arg(long, value_name = "ADDR")]
    pub bind: Option<String>,

    /// Bearer token required on every HTTP request (whitespace is trimmed).
    #[arg(long, value_name = "TOKEN")]
    pub token: Option<String>,

    /// Origin admitted by the HTTP Origin check (repeatable; this is not CORS).
    #[arg(long = "allow-origin", value_name = "ORIGIN")]
    pub allow_origin: Vec<String>,

    /// Increase logging detail (repeat for more: -vv).
    #[arg(short, long, action = ArgAction::Count)]
    pub verbose: u8,
}

/// Accept an empty `--skills ""` value so [`Config::resolve`] can drop it
/// instead of clap rejecting it before resolution (the CLI still replaces
/// the environment even when every entry is dropped).
fn parse_skill_path(raw: &str) -> Result<PathBuf, String> {
    Ok(PathBuf::from(raw))
}

/// Debug output with the raw `--token` value redacted: the command line is
/// the credential's source, and `{:?}` must never print it.
impl std::fmt::Debug for Cli {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Cli")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("instances", &self.instances)
            .field("protocol", &self.protocol)
            .field("timeout", &self.timeout)
            .field("execution_policy", &self.execution_policy)
            .field("t32_dir", &self.t32_dir)
            .field("hints", &self.hints)
            .field("cache_dir", &self.cache_dir)
            .field("skills", &self.skills)
            .field("bind", &self.bind)
            .field("token", &self.token.as_ref().map(|_| "<redacted>"))
            .field("allow_origin", &self.allow_origin)
            .field("verbose", &self.verbose)
            .finish()
    }
}

/// Resolved server configuration.
#[derive(Clone)]
pub struct Config {
    pub host: String,
    pub port: u16,
    /// Additional instance ports, excluding `port`, deduplicated in
    /// first-seen order.
    pub instances: Vec<u16>,
    pub protocol: Protocol,
    pub timeout: Duration,
    pub execution_policy: ExecutionPolicy,
    pub t32_dir: PathBuf,
    pub hints: Option<PathBuf>,
    pub cache_dir: PathBuf,
    pub skills: Vec<PathBuf>,
    pub bind: Option<SocketAddr>,
    pub token: Option<String>,
    pub allow_origins: Vec<String>,
    pub verbose: u8,
}

/// Debug output with the bearer token redacted: credential values must never
/// reach logs, panic messages, or diagnostics via `{:?}`.
impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("instances", &self.instances)
            .field("protocol", &self.protocol)
            .field("timeout", &self.timeout)
            .field("execution_policy", &self.execution_policy)
            .field("t32_dir", &self.t32_dir)
            .field("hints", &self.hints)
            .field("cache_dir", &self.cache_dir)
            .field("skills", &self.skills)
            .field("bind", &self.bind)
            .field("token", &self.token.as_ref().map(|_| "<redacted>"))
            .field("allow_origins", &self.allow_origins)
            .field("verbose", &self.verbose)
            .finish()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error(transparent)]
    Cli(#[from] clap::Error),
    #[error("invalid value for {name}: {value}")]
    Env { name: &'static str, value: String },
    #[error("{0}")]
    Settings(String),
}

const DEFAULT_TIMEOUT_SECS: f64 = 60.0;
const MIN_TIMEOUT_SECS: f64 = 0.1;
/// Upper bound of the configured connection timeout, matching the `connect`
/// tool's own clamp: every RCL exchange waits this long before giving up.
const MAX_TIMEOUT_SECS: f64 = 3600.0;

impl Config {
    /// Parse the process command line and environment.
    ///
    /// `clap` handles `--help`/`--version` and exits before this returns.
    pub fn load() -> Result<Self, ConfigError> {
        let cli = Cli::parse();
        Self::resolve(cli, |name| std::env::var(name).ok())
    }

    /// Parse an explicit argument list with an empty environment. Used by tests.
    ///
    /// The name mirrors `clap::Parser::try_parse_from`; it is not the
    /// `FromIterator` trait method, so the lint is allowed deliberately.
    #[allow(clippy::should_implement_trait)]
    pub fn from_iter<I, T>(args: I) -> Result<Self, ConfigError>
    where
        I: IntoIterator<Item = T>,
        T: Into<std::ffi::OsString> + Clone,
    {
        let cli = Cli::try_parse_from(args)?;
        Self::resolve(cli, |_| None)
    }

    /// Apply precedence: command line, then environment, then defaults.
    pub fn resolve<F>(cli: Cli, env: F) -> Result<Self, ConfigError>
    where
        F: Fn(&str) -> Option<String>,
    {
        // Environment values are trimmed uniformly (T32_INSTANCES already
        // documented this behavior): a whitespace-only value is absent, so
        // `T32_PORT= 20000 ` configures port 20000 instead of failing (or
        // worse, silently falling through to the default for a different
        // variable).
        let env = |name: &str| -> Option<String> {
            env(name)
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty())
        };

        let host = cli
            .host
            .or_else(|| env("T32_HOST"))
            .unwrap_or_else(|| "localhost".to_string());

        // Port 0 is a sentinel, not a Remote API endpoint: every other port
        // selector (`--instance`, `connect` `port`, per-call `instance`)
        // rejects it, and accepting it here would make the background
        // autoconnect retry port 0 forever instead of failing at startup.
        let port = match cli.port {
            Some(0) => {
                return Err(ConfigError::Env {
                    name: "--port",
                    value: "0".to_owned(),
                });
            }
            Some(p) => p,
            None => match env("T32_PORT") {
                Some(raw) => {
                    let port: u16 = raw.parse().map_err(|_| ConfigError::Env {
                        name: "T32_PORT",
                        value: raw.clone(),
                    })?;
                    if port == 0 {
                        return Err(ConfigError::Env {
                            name: "T32_PORT",
                            value: raw,
                        });
                    }
                    port
                }
                None => 20000,
            },
        };

        // Additional instance ports: one or more `--instance` values replace
        // the environment entirely; otherwise `T32_INSTANCES` is a
        // comma-separated list. Entries are trimmed, empty entries are
        // dropped, and each must be a non-zero `u16`. The resolved default
        // port is not repeated in the extra list, and duplicates collapse in
        // first-seen order. Invalid values surface as configuration errors
        // naming their source, never as clap parse errors.
        let parse_instance_ports =
            |values: Vec<String>, name: &'static str| -> Result<Vec<u16>, ConfigError> {
                let mut parsed = Vec::new();
                for value in values {
                    let value = value.trim();
                    if value.is_empty() {
                        continue;
                    }
                    let instance_port: u16 = value.parse().map_err(|_| ConfigError::Env {
                        name,
                        value: value.to_owned(),
                    })?;
                    if instance_port == 0 {
                        return Err(ConfigError::Env {
                            name,
                            value: value.to_owned(),
                        });
                    }
                    if instance_port != port && !parsed.contains(&instance_port) {
                        parsed.push(instance_port);
                    }
                }
                Ok(parsed)
            };

        let instances = if !cli.instances.is_empty() {
            parse_instance_ports(cli.instances.clone(), "--instance")?
        } else {
            match env("T32_INSTANCES") {
                Some(raw) => parse_instance_ports(
                    raw.split(',').map(str::to_owned).collect(),
                    "T32_INSTANCES",
                )?,
                None => Vec::new(),
            }
        };

        let protocol = match cli.protocol {
            Some(raw) => Protocol::from_str(&raw).map_err(|_| ConfigError::Env {
                name: "--protocol",
                value: raw,
            })?,
            None => match env("T32_PROTOCOL") {
                Some(raw) => Protocol::from_str(&raw).map_err(|_| ConfigError::Env {
                    name: "T32_PROTOCOL",
                    value: raw,
                })?,
                None => Protocol::Tcp,
            },
        };

        let timeout_raw = match cli.timeout {
            Some(v) => v,
            None => match env("T32_TIMEOUT") {
                Some(raw) => raw.parse::<f64>().map_err(|_| ConfigError::Env {
                    name: "T32_TIMEOUT",
                    value: raw,
                })?,
                None => DEFAULT_TIMEOUT_SECS,
            },
        };
        // Non-finite values fall back to the default rather than panicking
        // while building a Duration. A NaN must be handled explicitly:
        // `NaN.max(MIN)` yields MIN (0.1 s), not the default. Finite values
        // are clamped to [MIN, MAX] so an absurd argument cannot turn into a
        // multi-day wait on every RCL exchange.
        let timeout = if timeout_raw.is_finite() {
            Duration::try_from_secs_f64(timeout_raw.clamp(MIN_TIMEOUT_SECS, MAX_TIMEOUT_SECS))
                .unwrap_or_else(|_| Duration::from_secs_f64(DEFAULT_TIMEOUT_SECS))
        } else {
            Duration::from_secs_f64(DEFAULT_TIMEOUT_SECS)
        };

        let execution_policy = match cli.execution_policy {
            Some(raw) => ExecutionPolicy::parse(&raw).map_err(|_| ConfigError::Env {
                name: "--execution-policy",
                value: raw,
            })?,
            None => match env("T32_EXECUTION_POLICY") {
                Some(raw) => ExecutionPolicy::parse(&raw).map_err(|_| ConfigError::Env {
                    name: "T32_EXECUTION_POLICY",
                    value: raw,
                })?,
                None => ExecutionPolicy::Unrestricted,
            },
        };

        let t32_dir = PathBuf::from(
            cli.t32_dir
                .or_else(|| env("T32SYS"))
                .unwrap_or_else(|| "~/t32".to_string()),
        );

        let hints = cli.hints.or_else(|| env("T32_HINTS")).map(PathBuf::from);

        let cache_dir = PathBuf::from(
            cli.cache_dir
                .or_else(|| env("T32_CACHE_DIR"))
                .unwrap_or_else(|| "~/.cache/lauterbach-trace32-mcp".to_string()),
        );

        // One or more `--skills` values replace the environment entirely;
        // otherwise `T32_SKILLS` is a platform path list. Empty entries
        // (from doubled separators or an empty value) configure no root.
        // `~/` expansion happens in `T32Server::new`, like the other paths.
        let skills = if !cli.skills.is_empty() {
            cli.skills
                .into_iter()
                .filter(|path| !path.as_os_str().is_empty())
                .collect()
        } else {
            match env("T32_SKILLS") {
                Some(raw) => std::env::split_paths(&raw)
                    .filter(|path| !path.as_os_str().is_empty())
                    .collect(),
                None => Vec::new(),
            }
        };

        let bind = match cli.bind {
            Some(raw) => Some(raw.parse::<SocketAddr>().map_err(|_| ConfigError::Env {
                name: "--bind",
                value: raw,
            })?),
            None => match env("T32_BIND") {
                Some(raw) => Some(raw.parse::<SocketAddr>().map_err(|_| ConfigError::Env {
                    name: "T32_BIND",
                    value: raw,
                })?),
                None => None,
            },
        };

        // A token that trims to nothing is treated as absent: an empty bearer
        // token would otherwise satisfy the non-loopback requirement while
        // authenticating nothing. A CLI token that trims to nothing was
        // still given, so it counts as configured for the HTTP-only gate
        // below (it must not silently run stdio with no token at all);
        // captured before the value is moved into the resolution.
        let cli_token_given = cli.token.is_some();
        let token = cli
            .token
            .or_else(|| env("T32_TOKEN"))
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());

        let normalize_origins = |origins: Vec<String>| -> Vec<String> {
            origins
                .into_iter()
                .map(|origin| origin.trim().to_owned())
                .filter(|origin| !origin.is_empty())
                .collect()
        };

        // CLI values replace the environment entirely. `T32_ALLOW_ORIGINS` is
        // a comma-separated list; whitespace and empty entries are dropped.
        // A CLI `--allow-origin ""` was still given, so it must count for the
        // HTTP-only gate below even though normalization drops it.
        let cli_allow_origin_given = !cli.allow_origin.is_empty();
        let allow_origins = if cli_allow_origin_given {
            normalize_origins(cli.allow_origin)
        } else {
            match env("T32_ALLOW_ORIGINS") {
                Some(raw) => normalize_origins(raw.split(',').map(str::to_owned).collect()),
                None => Vec::new(),
            }
        };

        // Startup-time security gates: the HTTP-only options must never be
        // silently ignored, and a non-loopback bind exposes the debugger
        // beyond this machine, so it requires both a bearer token and an
        // explicit origin allowlist. Error text never echoes the token value.
        match bind {
            None => {
                if cli_token_given
                    || token.is_some()
                    || cli_allow_origin_given
                    || !allow_origins.is_empty()
                {
                    return Err(ConfigError::Settings(
                        "--token and --allow-origin require --bind (they only apply to the HTTP transport)"
                            .to_owned(),
                    ));
                }
            }
            Some(address) if !address.ip().is_loopback() => {
                if token.is_none() || allow_origins.is_empty() {
                    return Err(ConfigError::Settings(
                        "binding a non-loopback address requires a non-empty --token (T32_TOKEN) \
                         and at least one --allow-origin (T32_ALLOW_ORIGINS)"
                            .to_owned(),
                    ));
                }
            }
            Some(_) => {}
        }

        // rmcp parses each origin as a URL and silently drops entries
        // without a scheme, so `app.example` would pass the gates above and
        // then reject every real request; a non-numeric port is either
        // dropped the same way or treated as port-unspecified (matching
        // every port, looser than intended). Validate the shape here,
        // where the operator still sees it.
        for origin in &allow_origins {
            if !valid_origin(origin) {
                return Err(ConfigError::Settings(format!(
                    "invalid --allow-origin (T32_ALLOW_ORIGINS) entry {origin:?}: an origin is \
                     scheme://host[:port], like https://example.com"
                )));
            }
        }

        Ok(Self {
            host,
            port,
            instances,
            protocol,
            timeout,
            execution_policy,
            t32_dir,
            hints,
            cache_dir,
            skills,
            bind,
            token,
            allow_origins,
            verbose: cli.verbose,
        })
    }
}

/// Validate one `--allow-origin` entry with the same `http::Uri` grammar rmcp
/// uses for both allowlist entries and incoming `Origin` headers.
///
/// The scheme is matched ASCII-case-insensitively like rmcp (an uppercase
/// `HTTPS://` entry is accepted and matches). Structural validation comes from
/// `http::Uri`, which rejects spaces, non-ASCII garbage, and malformed IPv6
/// literals that the hand-rolled parser let through (rmcp then silently
/// dropped the entry, shrinking the allowlist behind the startup gate). On top
/// of that, a port must be a plain `u16` > 0 or the documented `host:*`
/// wildcard: rmcp drops non-numeric ports or treats `:port`-less entries as
/// matching every port. Userinfo (`user@host`) never appears in an `Origin`
/// header, so it is rejected; a path/query/fragment is rejected too.
fn valid_origin(origin: &str) -> bool {
    let origin = origin.trim();
    if origin.is_empty() || origin.contains(['#', '?']) {
        return false;
    }
    let (base, any_port) = match origin.strip_suffix(":*") {
        Some(base) => (base, true),
        None => (origin, false),
    };
    let Ok(uri) = axum::http::Uri::try_from(base) else {
        return false;
    };
    let Some(scheme) = uri.scheme_str() else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return false;
    }
    if uri
        .path_and_query()
        .is_some_and(|path| path.query().is_some() || !matches!(path.path(), "" | "/"))
    {
        return false;
    }
    let Some(authority) = uri.authority() else {
        return false;
    };
    let text = authority.as_str();
    if text.contains('@') || authority.host().is_empty() {
        return false;
    }
    let port = if let Some(literal) = text.strip_prefix('[') {
        // IPv6 literal: the host ends at `]` and must parse as an IPv6
        // address; only an optional `:port` may follow.
        let Some((host, tail)) = literal.split_once(']') else {
            return false;
        };
        if host.parse::<std::net::Ipv6Addr>().is_err() {
            return false;
        }
        if tail.is_empty() {
            None
        } else if let Some(port) = tail.strip_prefix(':') {
            Some(port)
        } else {
            return false;
        }
    } else if let Some((host, port)) = text.rsplit_once(':') {
        if host.is_empty() {
            return false;
        }
        Some(port)
    } else {
        None
    };
    match port {
        None => true,
        Some(port) => {
            !any_port
                && !port.is_empty()
                && port != "*"
                && port.parse::<u16>().is_ok_and(|number| number > 0)
        }
    }
}

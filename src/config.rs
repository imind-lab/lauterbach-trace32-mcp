// SPDX-License-Identifier: Apache-2.0

//! Server configuration: command line, environment variables, defaults.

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
#[derive(Debug, Clone, Parser)]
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
    #[arg(long, value_name = "DIR")]
    pub skills: Vec<PathBuf>,

    /// Increase logging detail (repeat for more: -vv).
    #[arg(short, long, action = ArgAction::Count)]
    pub verbose: u8,
}

/// Resolved server configuration.
#[derive(Debug, Clone)]
pub struct Config {
    pub host: String,
    pub port: u16,
    pub protocol: Protocol,
    pub timeout: Duration,
    pub execution_policy: ExecutionPolicy,
    pub t32_dir: PathBuf,
    pub hints: Option<PathBuf>,
    pub cache_dir: PathBuf,
    pub skills: Vec<PathBuf>,
    pub verbose: u8,
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error(transparent)]
    Cli(#[from] clap::Error),
    #[error("invalid value for {name}: {value}")]
    Env { name: &'static str, value: String },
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
        let host = cli
            .host
            .or_else(|| env("T32_HOST"))
            .unwrap_or_else(|| "localhost".to_string());

        let port = match cli.port {
            Some(p) => p,
            None => match env("T32_PORT") {
                Some(raw) => raw.parse::<u16>().map_err(|_| ConfigError::Env {
                    name: "T32_PORT",
                    value: raw,
                })?,
                None => 20000,
            },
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
        } else {
            match env("T32_SKILLS") {
                Some(raw) => std::env::split_paths(&raw)
                    .filter(|path| !path.as_os_str().is_empty())
                    .collect(),
                None => Vec::new(),
            }
        };

        Ok(Self {
            host,
            port,
            protocol,
            timeout,
            execution_policy,
            t32_dir,
            hints,
            cache_dir,
            skills,
            verbose: cli.verbose,
        })
    }
}

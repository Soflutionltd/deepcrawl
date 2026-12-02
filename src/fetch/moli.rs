//! Moli: a headless engine that runs JavaScript without Chrome, compiled into this program.
//!
//! Each page is read by a short-lived copy of this same executable, started in engine
//! mode: Moli starts in a few milliseconds, and a page that makes the engine crash or
//! hang takes that copy down, not the server.

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::{ExitCode, Stdio};
use std::sync::Arc;
use std::time::Duration;

use clap::Parser;
use moli::app::ServeTransport;
use moli::cli::{Cli, Commands, normalize_args_for_compat};
use serde::Deserialize;
use tokio::io::AsyncReadExt;
use tokio::process::{Child, Command};
use url::Url;

use super::gate::Gate;
use super::{Engine, EngineError, FetchedPage};
use crate::budget::{Budget, BudgetError};
use crate::guard::{AddressPolicy, GuardError, check_host, check_url};

/// The only variables of the server's environment the engine is started with. Everything
/// else is withheld: Moli reads proxy settings and many options of its own from the
/// environment, and a proxy resolves names itself, out of reach of the address policy.
const PASSED_ENVIRONMENT: [&str; 12] = [
    "HOME",
    "PATH",
    "TMPDIR",
    "LANG",
    "LC_ALL",
    "USER",
    "SystemRoot",
    "TEMP",
    "TMP",
    "USERPROFILE",
    "LOCALAPPDATA",
    "APPDATA",
];

/// The variables Moli reads its proxy from, set only when the user named one.
const PROXY_ENVIRONMENT: [&str; 4] = ["http_proxy", "https_proxy", "HTTP_PROXY", "HTTPS_PROXY"];

/// First argument that makes this executable run as the Moli engine instead of the server.
pub const ENGINE_ARGUMENT: &str = "--moli-engine";
const PAGE_TIMEOUT: Duration = Duration::from_secs(25);
/// What the answer of Moli holds besides the page: its headers and its redirects.
const ANSWER_OVERHEAD: u64 = 1024 * 1024;
/// How much of what Moli says went wrong is kept.
const KEPT_STDERR: usize = 64 * 1024;
/// Moli stops waiting for the page a little before we stop waiting for Moli.
const PROCESS_GRACE: Duration = Duration::from_secs(5);

#[derive(Debug, Deserialize)]
struct MoliOutput {
    final_url: String,
    status: u16,
    html: String,
}

#[derive(Debug, Clone)]
pub struct MoliFetcher {
    executable: PathBuf,
    policy: AddressPolicy,
    /// The local proxy the engine is started behind: everything it sends goes through it.
    gate: Arc<Gate>,
}

/// Runs the Moli engine with the arguments that followed [`ENGINE_ARGUMENT`], as the
/// `moli` command line would, and returns the exit code it would have ended with.
pub fn run_engine(arguments: impl Iterator<Item = OsString>) -> ExitCode {
    let command_line = std::iter::once(OsString::from("moli")).chain(arguments);
    let mut cli = Cli::parse_from(normalize_args_for_compat(command_line));
    // Engine mode exists to read one page. Moli's other commands, a debugging server and
    // an importer of browser cookies, are not offered through this executable.
    let Commands::Fetch(fetch) = &mut cli.command else {
        eprintln!(
            "Error: engine mode only reads pages\nReason: only the fetch command is available"
        );
        return ExitCode::from(2);
    };
    // Whatever the caller passed, a page read here never reaches a private address.
    fetch.common.block_private_networks = true;
    let threads = moli::runtime_thread_budget::tokio_runtime_thread_budget();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(threads)
        .max_blocking_threads(threads)
        .enable_all()
        .build();
    let runtime = match runtime {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("Error: the engine could not start\nReason: {error}");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(moli::app::run_with_transport(cli, ServeTransport::Tcp)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            // If stderr itself is gone, the exit code still tells the server the read failed.
            let _reported = moli::app::write_error_report(&mut std::io::stderr().lock(), &error);
            moli::app::error_exit_code(&error)
        }
    }
}

impl MoliFetcher {
    /// The engine inside this very executable. `None` when the program cannot tell where it is.
    pub fn embedded(policy: AddressPolicy, gate: Arc<Gate>) -> Option<Self> {
        // A test binary has no engine mode: started with the argument, it would run its tests.
        if cfg!(test) {
            return None;
        }
        let executable = std::env::current_exe().ok()?;
        Some(Self {
            executable,
            policy,
            gate,
        })
    }

    pub async fn fetch(&self, url: &Url) -> Result<FetchedPage, EngineError> {
        // What the page downloads is counted against the tool call that asked for it.
        let budget = Budget::current();
        let lease = self.gate.lease(budget.clone()).await?;
        let mut engine = Command::new(&self.executable);
        engine.env_clear();
        for name in PASSED_ENVIRONMENT {
            if let Some(value) = std::env::var_os(name) {
                engine.env(name, value);
            }
        }
        // Handed over in the environment, as Moli reads it: on the command line the
        // token would show in the list of processes of this machine.
        for name in PROXY_ENVIRONMENT {
            engine.env(name, lease.url_with_token());
        }
        let mut process = engine
            .args([
                ENGINE_ARGUMENT,
                "fetch",
                "--dump",
                "json",
                "--block-private-networks",
                "--timeout-ms",
            ])
            .arg(PAGE_TIMEOUT.as_millis().to_string())
            .arg(url.as_str())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|error| EngineError::Unavailable(error.to_string()))?;
        // The answer carries the page as JSON text, which escaping makes longer than the page.
        let answer_limit = budget
            .response_limit()
            .saturating_mul(2)
            .saturating_add(ANSWER_OVERHEAD);
        let limit = PAGE_TIMEOUT + PROCESS_GRACE;
        let output = tokio::time::timeout(limit, collect(&mut process, answer_limit))
            .await
            .map_err(|_| EngineError::Timeout(limit.as_secs()))?
            .map_err(|error| EngineError::Unavailable(error.to_string()))?
            .ok_or(BudgetError::Response(budget.response_limit()))?;
        // A page cut short by the budget is not the page: what Moli made of it is not returned.
        budget.spend(0)?;

        if !output.status.success() {
            return Err(failure(&String::from_utf8_lossy(&output.stderr), url));
        }
        let page: MoliOutput = serde_json::from_slice(&output.stdout).map_err(|error| {
            EngineError::Failed(format!("unreadable answer from moli: {error}"))
        })?;
        if page.status >= 400 {
            return Err(EngineError::Status(page.status));
        }
        if page.html.trim().is_empty() {
            return Err(EngineError::Empty);
        }
        if page.html.len() as u64 > budget.response_limit() {
            return Err(BudgetError::Response(budget.response_limit()).into());
        }
        let final_url =
            Url::parse(&page.final_url).map_err(|_| GuardError::Invalid(page.final_url.clone()))?;
        // Moli's own list of private ranges is shorter than ours: where the page ended up
        // after its redirects is judged by our policy before its content is handed over.
        check_url(&final_url, self.policy)?;
        check_host(&final_url, self.policy).await?;
        Ok(FetchedPage {
            html: page.html,
            final_url,
            engine: Engine::Moli,
        })
    }
}

/// What the engine process left: how it ended, its answer and what it said went wrong.
struct Output {
    status: std::process::ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

/// Waits for the engine and reads what it writes. `None` when its answer is longer than
/// `answer_limit`: the process is then left to be killed, its answer unread.
async fn collect(process: &mut Child, answer_limit: u64) -> std::io::Result<Option<Output>> {
    let missing = || std::io::Error::other("the engine was started without its pipes");
    let stdout = process.stdout.take().ok_or_else(missing)?;
    let mut stderr = process.stderr.take().ok_or_else(missing)?;
    let mut answer = Vec::new();
    let mut said = Vec::new();
    let reading = async {
        stdout
            .take(answer_limit.saturating_add(1))
            .read_to_end(&mut answer)
            .await
    };
    // Read to its end so that the engine never waits on a full pipe; only the start is kept.
    let listening = async {
        let mut chunk = [0u8; 4096];
        loop {
            match stderr.read(&mut chunk).await? {
                0 => return Ok::<(), std::io::Error>(()),
                read if said.len() < KEPT_STDERR => said.extend_from_slice(&chunk[..read]),
                _ => {}
            }
        }
    };
    let (read, listened) = tokio::join!(reading, listening);
    read?;
    listened?;
    if answer.len() as u64 > answer_limit {
        return Ok(None);
    }
    Ok(Some(Output {
        status: process.wait().await?,
        stdout: answer,
        stderr: said,
    }))
}

/// Turns what Moli wrote on stderr into an error; a private-network refusal stops every engine.
fn failure(stderr: &str, url: &Url) -> EngineError {
    if stderr.contains("blocked private network address") {
        let host = url.host_str().unwrap_or_default().to_owned();
        return GuardError::PrivateAddress(host).into();
    }
    let reason = stderr
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    EngineError::Failed(if reason.is_empty() {
        "moli exited with an error".to_owned()
    } else {
        reason
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page_url() -> Url {
        Url::parse("https://intranet.example/").expect("test address parses")
    }

    #[test]
    fn a_private_network_refusal_is_a_guard_error() {
        let stderr = "Error: failed to fetch `https://intranet.example/`\nReason: blocked private network address `10.0.0.5` for `https://intranet.example/`\n";
        let error = failure(stderr, &page_url());
        assert!(
            matches!(&error, EngineError::Guard(GuardError::PrivateAddress(host)) if host == "intranet.example"),
            "got {error}"
        );
    }

    #[test]
    fn other_failures_keep_what_moli_said() {
        let error = failure("Error: failed to fetch\n\nReason: timed out\n", &page_url());
        assert_eq!(
            error.to_string(),
            "Error: failed to fetch Reason: timed out"
        );
        assert_eq!(
            failure("", &page_url()).to_string(),
            "moli exited with an error"
        );
    }

    #[test]
    fn the_json_answer_is_read() {
        let raw = r#"{"final_url":"https://example.org/","status":200,"title":"T","headers":[],"redirect_chain":[],"html":"<p>hi</p>"}"#;
        let page: MoliOutput = serde_json::from_str(raw).expect("the answer parses");
        assert_eq!(
            (page.final_url.as_str(), page.status, page.html.as_str()),
            ("https://example.org/", 200, "<p>hi</p>")
        );
    }
}

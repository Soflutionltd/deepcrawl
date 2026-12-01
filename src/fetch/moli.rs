//! Moli: a headless engine that runs JavaScript without Chrome, compiled into this program.
//!
//! Each page is read by a short-lived copy of this same executable, started in engine
//! mode: Moli starts in a few milliseconds, and a page that makes the engine crash or
//! hang takes that copy down, not the server.

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::{ExitCode, Stdio};
use std::time::Duration;

use clap::Parser;
use moli::app::ServeTransport;
use moli::cli::{Cli, normalize_args_for_compat};
use serde::Deserialize;
use tokio::process::Command;
use url::Url;

use super::{Engine, EngineError, FetchedPage};
use crate::guard::GuardError;

/// First argument that makes this executable run as the Moli engine instead of the server.
pub const ENGINE_ARGUMENT: &str = "--moli-engine";
const PAGE_TIMEOUT: Duration = Duration::from_secs(25);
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
}

/// Runs the Moli engine with the arguments that followed [`ENGINE_ARGUMENT`], as the
/// `moli` command line would, and returns the exit code it would have ended with.
pub fn run_engine(arguments: impl Iterator<Item = OsString>) -> ExitCode {
    let command_line = std::iter::once(OsString::from("moli")).chain(arguments);
    let cli = Cli::parse_from(normalize_args_for_compat(command_line));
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
    pub fn embedded() -> Option<Self> {
        // A test binary has no engine mode: started with the argument, it would run its tests.
        if cfg!(test) {
            return None;
        }
        let executable = std::env::current_exe().ok()?;
        Some(Self { executable })
    }

    pub async fn fetch(&self, url: &Url) -> Result<FetchedPage, EngineError> {
        let run = Command::new(&self.executable)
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
            .output();
        let limit = PAGE_TIMEOUT + PROCESS_GRACE;
        let output = tokio::time::timeout(limit, run)
            .await
            .map_err(|_| EngineError::Timeout(limit.as_secs()))?
            .map_err(|error| EngineError::Unavailable(error.to_string()))?;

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
        let final_url =
            Url::parse(&page.final_url).map_err(|_| GuardError::Invalid(page.final_url.clone()))?;
        Ok(FetchedPage {
            html: page.html,
            final_url,
            engine: Engine::Moli,
        })
    }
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

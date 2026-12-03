//! A document read by a short-lived copy of this executable.
//!
//! The copy gets the file on its input and writes what it read to its output: a damaged
//! or hostile file that makes it crash, hang or run out of memory takes that copy down,
//! not the server.

use std::path::Path;
use std::process::Stdio;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

/// How much of what the reader says went wrong is kept.
const KEPT_STDERR: usize = 64 * 1024;

/// Why a reader gave no answer.
#[derive(Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The reader could not be started or talked to.
    Unavailable(String),
    /// The reader ended with an error: the first thing it said, or why it stopped.
    Stopped(String),
    /// The reader wrote more than it is allowed to.
    TooMuch,
}

/// Starts this executable with `argument`, hands it the file and returns what it wrote,
/// never read past `max_answer` bytes. Dropping the call kills the reader.
pub async fn ask(
    executable: &Path,
    argument: &str,
    bytes: &[u8],
    max_answer: u64,
) -> Result<Vec<u8>, Refusal> {
    let unavailable = |error: std::io::Error| Refusal::Unavailable(error.to_string());
    let mut reader = Command::new(executable)
        .arg(argument)
        // The reader needs nothing from the server's environment.
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(unavailable)?;
    let mut input = reader
        .stdin
        .take()
        .ok_or_else(|| Refusal::Unavailable("the reader has no input".to_owned()))?;
    let missing = || Refusal::Unavailable("the reader has no output".to_owned());
    let output = reader.stdout.take().ok_or_else(missing)?;
    let mut errors = reader.stderr.take().ok_or_else(missing)?;
    let mut answer = Vec::new();
    let mut said = Vec::new();
    // A reader that died early shows in its exit status, not in this write.
    let sending = async {
        let sent = input.write_all(bytes).await;
        drop(input);
        Ok(sent)
    };
    // Never past the limit: a small file can describe a text without end.
    let reading = async {
        output
            .take(max_answer + 1)
            .read_to_end(&mut answer)
            .await
            .map_err(unavailable)?;
        if answer.len() as u64 > max_answer {
            return Err(Refusal::TooMuch);
        }
        Ok(())
    };
    // Read to its end so that the reader never waits on a full pipe; only the start is kept.
    let listening = async {
        let mut chunk = [0u8; 4096];
        loop {
            match errors.read(&mut chunk).await.map_err(unavailable)? {
                0 => return Ok(()),
                read if said.len() < KEPT_STDERR => said.extend_from_slice(&chunk[..read]),
                _ => {}
            }
        }
    };
    // The first refusal ends the three: the reader, dropped with this call, is then killed.
    let (sent, (), ()) = tokio::try_join!(sending, reading, listening)?;
    let status = reader.wait().await.map_err(unavailable)?;
    if !status.success() {
        let said = String::from_utf8_lossy(&said);
        let reason = said.lines().map(str::trim).find(|line| !line.is_empty());
        return Err(Refusal::Stopped(match (reason, sent) {
            (Some(reason), _) => reason.to_owned(),
            (None, Err(error)) => error.to_string(),
            (None, Ok(())) => "the reader stopped without a reason".to_owned(),
        }));
    }
    Ok(answer)
}

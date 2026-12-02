//! PDF documents, read as text.
//!
//! Like a page given to Moli, a PDF is read by a short-lived copy of this executable:
//! a damaged or hostile file that makes the reader crash, hang or run out of memory
//! takes that copy down, not the server.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{ExitCode, Stdio};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

/// First argument that makes this executable read one PDF from its input instead of serving.
pub const READER_ARGUMENT: &str = "--pdf-text";
const READ_TIMEOUT: Duration = Duration::from_secs(30);
/// A larger file is refused before it is handed to the reader.
pub const MAX_PDF_BYTES: usize = 50 * 1024 * 1024;
/// The answer of the reader is not read past this: the text of the pages, as JSON.
const MAX_ANSWER_BYTES: u64 = 64 * 1024 * 1024;
/// How much of what the reader says went wrong is kept.
const KEPT_STDERR: usize = 64 * 1024;
/// How far into a file its `%PDF-` signature may sit: some servers put a few bytes before it.
const SIGNATURE_WINDOW: usize = 1024;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum PdfError {
    #[error("the PDF is {megabytes} MB, more than the {} MB read", MAX_PDF_BYTES / 1024 / 1024)]
    TooLarge { megabytes: usize },
    #[error("the PDF reader is not available ({0})")]
    Unavailable(String),
    #[error("the PDF could not be read ({0})")]
    Unreadable(String),
    #[error("the PDF reader gave no answer within {0} s")]
    Timeout(u64),
    #[error("the PDF has no text: its pages are images, which need OCR")]
    NoText,
    #[error("the text of the PDF is more than the {} MB read", MAX_ANSWER_BYTES / 1024 / 1024)]
    TooMuchText,
}

/// What the reader writes out: the text of each page, in order.
#[derive(Debug, Serialize, Deserialize)]
struct Pages {
    pages: Vec<String>,
}

/// True when the bytes are a PDF file, whatever the server called them.
pub fn looks_like_pdf(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(SIGNATURE_WINDOW)];
    head.windows(5).any(|window| window == b"%PDF-")
}

/// Reads one PDF from standard input and writes the text of its pages to standard output.
pub fn run_reader() -> ExitCode {
    let mut bytes = Vec::new();
    if let Err(error) = std::io::stdin().lock().read_to_end(&mut bytes) {
        eprintln!("the file could not be received: {error}");
        return ExitCode::FAILURE;
    }
    let pages = match pdf_extract::extract_text_from_mem_by_pages(&bytes) {
        Ok(pages) => pages,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
    };
    let written = serde_json::to_vec(&Pages { pages })
        .map_err(|error| error.to_string())
        .and_then(|answer| {
            std::io::stdout()
                .lock()
                .write_all(&answer)
                .map_err(|error| error.to_string())
        });
    match written {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("the text could not be handed back: {error}");
            ExitCode::FAILURE
        }
    }
}

#[derive(Debug, Clone)]
pub struct PdfReader {
    executable: PathBuf,
}

impl PdfReader {
    /// The reader inside this very executable. `None` when the program cannot tell where it is.
    pub fn embedded() -> Option<Self> {
        // A test binary has no reader mode: started with the argument, it would run its tests.
        if cfg!(test) {
            return None;
        }
        let executable = std::env::current_exe().ok()?;
        Some(Self { executable })
    }

    /// The text of the document as markdown, one section per page when it has several.
    pub async fn read(&self, bytes: &[u8]) -> Result<String, PdfError> {
        if bytes.len() > MAX_PDF_BYTES {
            return Err(PdfError::TooLarge {
                megabytes: bytes.len() / 1024 / 1024,
            });
        }
        let run = self.run(bytes);
        let pages = tokio::time::timeout(READ_TIMEOUT, run)
            .await
            .map_err(|_| PdfError::Timeout(READ_TIMEOUT.as_secs()))??;
        let markdown = to_markdown(&pages);
        if markdown.is_empty() {
            return Err(PdfError::NoText);
        }
        Ok(markdown)
    }

    async fn run(&self, bytes: &[u8]) -> Result<Vec<String>, PdfError> {
        let unavailable = |error: std::io::Error| PdfError::Unavailable(error.to_string());
        let mut reader = Command::new(&self.executable)
            .arg(READER_ARGUMENT)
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
            .ok_or_else(|| PdfError::Unavailable("the reader has no input".to_owned()))?;
        let missing = || PdfError::Unavailable("the reader has no output".to_owned());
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
                .take(MAX_ANSWER_BYTES + 1)
                .read_to_end(&mut answer)
                .await
                .map_err(unavailable)?;
            if answer.len() as u64 > MAX_ANSWER_BYTES {
                return Err(PdfError::TooMuchText);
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
            return Err(PdfError::Unreadable(match (reason, sent) {
                (Some(reason), _) => reason.to_owned(),
                (None, Err(error)) => error.to_string(),
                (None, Ok(())) => "the reader stopped without a reason".to_owned(),
            }));
        }
        let answer: Pages = serde_json::from_slice(&answer)
            .map_err(|error| PdfError::Unreadable(error.to_string()))?;
        Ok(answer.pages)
    }
}

/// Pages as markdown: the text alone for a single page, a `## Page n` section each otherwise.
fn to_markdown(pages: &[String]) -> String {
    let texts: Vec<(usize, String)> = pages
        .iter()
        .enumerate()
        .map(|(index, page)| (index + 1, tidy(page)))
        .filter(|(_, text)| !text.is_empty())
        .collect();
    match texts.as_slice() {
        [] => String::new(),
        [(_, text)] if pages.len() == 1 => text.clone(),
        several => several
            .iter()
            .map(|(number, text)| format!("## Page {number}\n\n{text}"))
            .collect::<Vec<_>>()
            .join("\n\n"),
    }
}

/// Drops the spaces at the end of lines and the runs of empty lines extraction leaves behind.
fn tidy(page: &str) -> String {
    let mut lines: Vec<&str> = Vec::new();
    for line in page.lines().map(str::trim_end) {
        if line.is_empty() && lines.last().is_none_or(|last| last.is_empty()) {
            continue;
        }
        lines.push(line);
    }
    lines.join("\n").trim().to_owned()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A one-page PDF saying `text`, built by hand so that the tests need no file.
    pub fn sample_pdf(text: &str) -> Vec<u8> {
        let stream = format!("BT /F1 24 Tf 72 720 Td ({text}) Tj ET");
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_owned(),
            format!("<< /Length {} >>\nstream\n{stream}\nendstream", stream.len()),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_owned(),
        ];
        let mut file = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for (index, object) in objects.iter().enumerate() {
            offsets.push(file.len());
            file.extend_from_slice(format!("{} 0 obj\n{object}\nendobj\n", index + 1).as_bytes());
        }
        let table = file.len();
        file.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
        );
        for offset in offsets {
            file.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        file.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{table}\n%%EOF\n",
                objects.len() + 1
            )
            .as_bytes(),
        );
        file
    }

    #[test]
    fn a_pdf_is_recognised_by_its_signature_not_by_its_name() {
        assert!(looks_like_pdf(&sample_pdf("Hello")));
        assert!(looks_like_pdf(b"\xef\xbb\xbf\r\n%PDF-1.7\n"));
        assert!(!looks_like_pdf(b"<html><body>%PD</body></html>"));
        assert!(!looks_like_pdf(b""));
    }

    #[test]
    fn the_text_of_a_pdf_is_extracted() {
        let pages = pdf_extract::extract_text_from_mem_by_pages(&sample_pdf("Quarterly report"))
            .expect("the sample is a valid PDF");
        assert_eq!(to_markdown(&pages), "Quarterly report");
    }

    #[test]
    fn several_pages_become_sections_and_empty_ones_are_left_out() {
        let pages = [
            "First page  \n\n\n\nstill first\n".to_owned(),
            "  \n".to_owned(),
            "Third page".to_owned(),
        ];
        assert_eq!(
            to_markdown(&pages),
            "## Page 1\n\nFirst page\n\nstill first\n\n## Page 3\n\nThird page"
        );
        assert_eq!(to_markdown(&["\n \n".to_owned()]), "");
        assert_eq!(to_markdown(&[]), "");
    }

    /// A reader that never stops writing is cut off at the limit, well before the time limit.
    #[cfg(unix)]
    #[tokio::test]
    async fn an_answer_without_end_is_refused_at_the_limit() {
        // `yes` repeats its argument for ever and never reads what it is sent.
        let reader = PdfReader {
            executable: PathBuf::from("/usr/bin/yes"),
        };
        let started = std::time::Instant::now();
        let refusal = reader.read(&sample_pdf("Hello")).await;
        assert_eq!(refusal, Err(PdfError::TooMuchText));
        assert!(
            started.elapsed() < READ_TIMEOUT / 2,
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn a_file_too_large_is_refused_before_it_is_read() {
        let reader = PdfReader {
            executable: PathBuf::from("/nonexistent"),
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("a runtime builds");
        let refusal = runtime.block_on(reader.read(&vec![0; MAX_PDF_BYTES + 1]));
        assert_eq!(refusal, Err(PdfError::TooLarge { megabytes: 50 }));
    }
}

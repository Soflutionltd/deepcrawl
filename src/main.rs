//! deepcrawl: an MCP server that reads public web pages as markdown.
//!
//! One executable, four roles. Started plainly, it is the MCP server. Started with a
//! command, it runs that command and ends: see [`cli`]. Started by the server with
//! [`fetch::moli::ENGINE_ARGUMENT`] first, it is the browser engine reading one page;
//! with [`pdf::READER_ARGUMENT`] or [`office::READER_ARGUMENT`], it reads one PDF or
//! one office document from its input.

mod budget;
mod cache;
mod cli;
mod clone;
mod data;
mod extract;
mod fetch;
mod guard;
mod init;
mod mcp;
mod office;
mod pdf;
mod proxy;
mod reader;
mod robots;
mod search;
mod site;
mod sitemap;
mod track;

use std::ffi::OsStr;
use std::process::ExitCode;

use rmcp::ServiceExt;

fn main() -> ExitCode {
    let mut arguments = std::env::args_os().skip(1).peekable();
    if arguments.peek().map(|first| first.as_os_str())
        == Some(OsStr::new(fetch::moli::ENGINE_ARGUMENT))
    {
        return fetch::moli::run_engine(arguments.skip(1));
    }
    if arguments.peek().map(|first| first.as_os_str()) == Some(OsStr::new(pdf::READER_ARGUMENT)) {
        return pdf::run_reader();
    }
    if arguments.peek().map(|first| first.as_os_str()) == Some(OsStr::new(office::READER_ARGUMENT))
    {
        return office::run_reader();
    }
    if arguments.peek().is_some_and(|first| cli::is_asked(first)) {
        return cli::run();
    }
    match serve() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("deepcrawl-mcp: {error}");
            ExitCode::FAILURE
        }
    }
}

fn serve() -> Result<(), Box<dyn std::error::Error>> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let ended = runtime.block_on(run());
    // After a signal the runtime is not waited for: the thread reading standard input
    // only returns when the host closes it, which that host may never do. When the input
    // was closed, the runtime ends as usual, once what was being written is written.
    if matches!(ended, Ok(Ended::AskedToStop)) {
        runtime.shutdown_background();
    }
    ended.map(|_| ())
}

/// What ended the session.
enum Ended {
    InputClosed,
    AskedToStop,
}

async fn run() -> Result<Ended, Box<dyn std::error::Error>> {
    // A proxy that cannot be used stops the server here, with the reason: reading
    // without it would send requests from an address the user meant to keep out of them.
    let proxy = proxy::Proxy::from_environment(guard::AddressPolicy::PublicOnly).await?;
    // A limit that cannot be read stops the server too: a typo must never lift one.
    let limits = budget::Limits::from_environment()?;
    let server = mcp::Deepcrawl::new(proxy, limits)?;
    // A host ends a server by closing its input, or by asking the process to stop,
    // which it may do before it has said anything.
    let stop = asked_to_stop();
    tokio::pin!(stop);
    let service = tokio::select! {
        service = server.clone().serve(rmcp::transport::stdio()) => service?,
        () = &mut stop => return Ok(Ended::AskedToStop),
    };
    let stopped = tokio::select! {
        stopped = service.waiting() => Some(stopped),
        () = &mut stop => None,
    };
    // Whatever ended the session, the Chrome it may have started must not outlive it.
    server.shutdown().await;
    match stopped {
        Some(stopped) => {
            stopped?;
            Ok(Ended::InputClosed)
        }
        None => Ok(Ended::AskedToStop),
    }
}

/// Returns when the process is asked to stop: SIGTERM or SIGINT, Ctrl-C on Windows.
#[cfg(unix)]
async fn asked_to_stop() {
    use tokio::signal::unix::{SignalKind, signal};

    let (Ok(mut terminate), Ok(mut interrupt)) = (
        signal(SignalKind::terminate()),
        signal(SignalKind::interrupt()),
    ) else {
        // Without handlers the signals keep their default effect: the process still stops.
        return std::future::pending().await;
    };
    tokio::select! {
        _ = terminate.recv() => {}
        _ = interrupt.recv() => {}
    }
}

#[cfg(not(unix))]
async fn asked_to_stop() {
    if tokio::signal::ctrl_c().await.is_err() {
        std::future::pending::<()>().await;
    }
}

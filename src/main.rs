//! deepcrawl: an MCP server that reads public web pages as markdown.
//!
//! One executable, three roles. Started plainly, it is the MCP server. Started by the
//! server with [`fetch::moli::ENGINE_ARGUMENT`] first, it is the browser engine reading
//! one page; with [`pdf::READER_ARGUMENT`], it reads one PDF from its input.

mod cache;
mod clone;
mod data;
mod extract;
mod fetch;
mod guard;
mod mcp;
mod pdf;
mod proxy;
mod robots;
mod site;
mod sitemap;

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
    match serve() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("deepcrawl-mcp: {error}");
            ExitCode::FAILURE
        }
    }
}

#[tokio::main]
async fn serve() -> Result<(), Box<dyn std::error::Error>> {
    // A proxy that cannot be used stops the server here, with the reason: reading
    // without it would send requests from an address the user meant to keep out of them.
    let proxy = proxy::Proxy::from_environment(guard::AddressPolicy::PublicOnly).await?;
    let server = mcp::Deepcrawl::new(proxy)?;
    let service = server.clone().serve(rmcp::transport::stdio()).await?;
    let stopped = service.waiting().await;
    // Whatever ended the session, the Chrome it may have started must not outlive it.
    server.shutdown().await;
    stopped?;
    Ok(())
}

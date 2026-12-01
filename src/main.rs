//! deepcrawl: an MCP server that reads public web pages as markdown.
//!
//! One executable, two roles. Started plainly, it is the MCP server. Started by the
//! server with [`fetch::moli::ENGINE_ARGUMENT`] first, it is the browser engine reading
//! one page.

mod cache;
mod clone;
mod extract;
mod fetch;
mod guard;
mod mcp;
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
    let server = mcp::Deepcrawl::new()?;
    let service = server.clone().serve(rmcp::transport::stdio()).await?;
    let stopped = service.waiting().await;
    // Whatever ended the session, the Chrome it may have started must not outlive it.
    server.shutdown().await;
    stopped?;
    Ok(())
}

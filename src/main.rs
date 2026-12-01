//! deepcrawl: an MCP server that reads public web pages as markdown.

mod cache;
mod extract;
mod fetch;
mod guard;
mod mcp;
mod robots;
mod site;
mod sitemap;

use rmcp::ServiceExt;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let server = mcp::Deepcrawl::new()?;
    let service = server.clone().serve(rmcp::transport::stdio()).await?;
    let stopped = service.waiting().await;
    // Whatever ended the session, the Chrome it may have started must not outlive it.
    server.shutdown().await;
    stopped?;
    Ok(())
}

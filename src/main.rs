//! deepcrawl: an MCP server that reads public web pages as markdown.

mod extract;
mod fetch;
mod guard;
mod mcp;

use rmcp::ServiceExt;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let server = mcp::Deepcrawl::new()?;
    let service = server.serve(rmcp::transport::stdio()).await?;
    service.waiting().await?;
    Ok(())
}

//! bonsai-mcp: a stdio MCP server over the bonsai Contract facade.
//!
//! Launch as a child process (OpenCode, Claude, any MCP host). stdout is the
//! protocol channel; diagnostics must go to stderr.

mod server;

use rmcp::transport::stdio;
use rmcp::ServiceExt;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let server = server::BonsaiServer::from_env()
        .map_err(|e| -> Box<dyn std::error::Error> { format!("bonsai-mcp: {e}").into() })?;
    let service = server.serve(stdio()).await?;
    service.waiting().await?;
    Ok(())
}

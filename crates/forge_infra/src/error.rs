use std::time::Duration;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The connection dropped after a `tools/call` request was handed to the
    /// transport, so the server may or may not have run the tool. The call is
    /// not re-sent because a side-effecting tool could run twice.
    #[error(
        "Lost the connection to the MCP server while calling tool '{tool}'. The tool may or may not have run, so it was not retried. Check its effects before calling it again."
    )]
    McpCallInterrupted { tool: String },

    /// A request to an MCP server took longer than that server's `timeout`
    /// setting.
    #[error("MCP request '{request}' timed out after {}s (the server's timeout setting)", .timeout.as_secs())]
    McpTimeout { request: String, timeout: Duration },

    #[error("Unexpected response from the MCP server to '{0}'")]
    UnexpectedMcpResponse(&'static str),
}

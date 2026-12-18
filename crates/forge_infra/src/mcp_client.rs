use std::borrow::Cow;
use std::collections::{BTreeMap, HashSet};
use std::future::Future;
use std::sync::{Arc, OnceLock, RwLock};
use std::time::Duration;

use backon::{ExponentialBuilder, Retryable};
use bstr::ByteSlice;
use forge_app::McpClientInfra;
use forge_domain::{
    Environment, Image, McpHttpServer, McpServerConfig, ToolDefinition, ToolName, ToolOutput,
};
use http::{HeaderName, HeaderValue};
use rmcp::model::{
    CallToolRequest, CallToolRequestParams, ClientInfo, ClientRequest, Implementation,
    InitializeRequestParams, PaginatedRequestParams, RawContent, ResourceContents, ServerResult,
};
use rmcp::service::{PeerRequestOptions, RunningService};
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::transport::{StreamableHttpClientTransport, TokioChildProcess};
use rmcp::{RoleClient, ServiceError, ServiceExt};
use schemars::Schema;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;

use crate::error::Error;

const VERSION: &str = match option_env!("APP_VERSION") {
    Some(val) => val,
    None => env!("CARGO_PKG_VERSION"),
};

type RmcpClient = RunningService<RoleClient, InitializeRequestParams>;

#[derive(Clone)]
pub struct ForgeMcpClient {
    client: Arc<RwLock<Option<Arc<RmcpClient>>>>,
    config: McpServerConfig,
    env_vars: BTreeMap<String, String>,
    environment: Environment,
    resolved_config: Arc<OnceLock<anyhow::Result<McpServerConfig>>>,
}

impl ForgeMcpClient {
    pub fn new(
        config: McpServerConfig,
        env_vars: &BTreeMap<String, String>,
        environment: Environment,
    ) -> Self {
        Self {
            client: Default::default(),
            config,
            env_vars: env_vars.clone(),
            environment,
            resolved_config: Arc::new(OnceLock::new()),
        }
    }

    /// Gets the resolved configuration, lazily initializing templates if needed
    fn get_resolved_config(&self) -> anyhow::Result<&McpServerConfig> {
        self.resolved_config
            .get_or_init(|| match &self.config {
                McpServerConfig::Http(http) => {
                    resolve_http_templates(http.clone(), &self.env_vars).map(McpServerConfig::Http)
                }
                x => Ok(x.clone()),
            })
            .as_ref()
            .map_err(|e| anyhow::anyhow!("{e}"))
    }

    fn client_info(&self) -> ClientInfo {
        ClientInfo::new(Default::default(), Implementation::new("Forge", VERSION))
    }

    /// Returns the cached connection, or connects to the MCP server if there is
    /// none or the cached one has closed.
    async fn connect(&self) -> anyhow::Result<Arc<RmcpClient>> {
        if let Some(client) = self.get_client() {
            if !client.is_closed() {
                return Ok(client);
            }
            // The server went away since the last request; start a new
            // connection instead of sending into a closed one.
            self.reset_client();
        }
        let client = with_timeout(
            self.request_timeout(),
            "initialize",
            self.create_connection(),
        )
        .await?;
        self.set_client(client.clone());
        Ok(client)
    }

    fn get_client(&self) -> Option<Arc<RmcpClient>> {
        self.client.read().ok().and_then(|guard| guard.clone())
    }

    fn set_client(&self, client: Arc<RmcpClient>) {
        if let Ok(mut guard) = self.client.write() {
            *guard = Some(client);
        }
    }

    async fn create_connection(&self) -> anyhow::Result<Arc<RmcpClient>> {
        let config = self.get_resolved_config()?;
        let client = match config {
            McpServerConfig::Stdio(stdio) => {
                let mut cmd = Command::new(stdio.command.clone());

                for (key, value) in &stdio.env {
                    cmd.env(key, value);
                }

                cmd.args(&stdio.args).kill_on_drop(true);

                // Use builder pattern to capture stderr
                let (transport, stderr) = TokioChildProcess::builder(cmd)
                    .stderr(std::process::Stdio::piped())
                    .spawn()?;

                // Spawn a task to drain stderr to prevent buffer overflow
                // If stderr fills up, the child process will block
                if let Some(stderr) = stderr {
                    tokio::spawn(async move {
                        let mut reader = BufReader::new(stderr).lines();
                        while let Ok(Some(line)) = reader.next_line().await {
                            tracing::warn!("MCP server stderr: {}", line);
                        }
                    });
                }
                Arc::new(self.client_info().serve(transport).await?)
            }
            McpServerConfig::Http(http) => {
                // Check if OAuth is explicitly disabled
                if http.is_oauth_disabled() {
                    // OAuth explicitly disabled - only try standard connection
                    Arc::new(self.create_standard_http_connection(http).await?)
                } else if let Some(oauth_config) = http.oauth_config() {
                    // OAuth explicitly configured - use it directly
                    // Do NOT allow interactive auth during normal connection
                    self.create_oauth_connection(http, oauth_config, false)
                        .await?
                } else {
                    // Auto-detect: try standard first, fall back to OAuth on
                    // auth errors
                    match self.create_standard_http_connection(http).await {
                        Ok(client) => Arc::new(client),
                        Err(e) => {
                            let error_str = e.to_string().to_lowercase();
                            if error_str.contains("401")
                                || error_str.contains("unauthorized")
                                || error_str.contains("authentication required")
                                || error_str.contains("auth required")
                                || error_str.contains("oauth")
                            {
                                tracing::info!(
                                    "Standard connection failed with auth error for: {}, trying stored credentials",
                                    http.url
                                );
                                // Try OAuth with stored credentials
                                // (non-interactive)
                                // If stored credentials exist, use them;
                                // otherwise error
                                let default_config = forge_domain::McpOAuthConfig::default();
                                self.create_oauth_connection(http, &default_config, false)
                                    .await?
                            } else {
                                return Err(e);
                            }
                        }
                    }
                }
            }
        };

        Ok(client)
    }

    /// Create a standard HTTP connection without OAuth
    async fn create_standard_http_connection(
        &self,
        http: &McpHttpServer,
    ) -> anyhow::Result<RmcpClient> {
        let config = StreamableHttpClientTransportConfig::with_uri(http.url.clone())
            .custom_headers(build_header_map(&http.headers));
        let transport = StreamableHttpClientTransport::from_config(config);
        Ok(self.client_info().serve(transport).await?)
    }

    /// Create an OAuth-enabled connection using rmcp's OAuth support.
    ///
    /// Uses rmcp's `AuthorizationManager` and `OAuthState` state machine which
    /// properly handle:
    /// 1. OAuth metadata discovery via RFC 8414
    /// 2. Dynamic client registration via RFC 7591
    /// 3. PKCE challenge/verifier generation and validation
    /// 4. CSRF state parameter generation and validation
    /// 5. Authorization code exchange for tokens
    /// 6. Token refresh via refresh_token grant
    /// 7. Token persistence via `CredentialStore` trait
    ///
    /// # Arguments
    /// * `allow_interactive` - If true, will open browser for user
    ///   authentication if no stored credentials exist. If false, returns an
    ///   error instead.
    async fn create_oauth_connection(
        &self,
        http: &McpHttpServer,
        oauth_config: &forge_domain::McpOAuthConfig,
        allow_interactive: bool,
    ) -> anyhow::Result<Arc<RmcpClient>> {
        use rmcp::transport::auth::{AuthorizationManager, OAuthState};

        use crate::auth::McpTokenStorage;

        let credential_store = McpTokenStorage::new(http.url.clone(), self.environment.clone());

        // First, try to use cached credentials with auto-refresh
        let mut auth_manager = AuthorizationManager::new(&http.url)
            .await
            .map_err(|e| anyhow::anyhow!("Failed to create OAuth manager: {}", e))?;

        auth_manager.set_credential_store(credential_store);

        // Try to load and use stored credentials (with automatic token refresh)
        match auth_manager.initialize_from_store().await {
            Ok(true) => {
                // Stored credentials loaded. Try to get a valid access token
                // (this auto-refreshes if expired and refresh_token is
                // available)
                match auth_manager.get_access_token().await {
                    Ok(token) => {
                        tracing::debug!("Using stored/refreshed OAuth token for: {}", http.url);
                        return self.connect_with_token(http, &token).await;
                    }
                    Err(e) => {
                        tracing::warn!(
                            "Stored token invalid for {}: {}, re-authenticating",
                            http.url,
                            e
                        );
                    }
                }
            }
            Ok(false) => {
                tracing::info!("No stored credentials for: {}", http.url);
            }
            Err(e) => {
                tracing::warn!("Failed to load stored credentials for {}: {}", http.url, e);
            }
        }

        // No valid cached credentials
        if !allow_interactive {
            // Interactive auth not allowed - return error with instructions
            return Err(anyhow::anyhow!(
                "MCP server '{}' requires authentication. Run 'mcp login <name>' to authenticate.",
                http.url
            ));
        }

        // Interactive auth allowed - start full OAuth authorization flow
        // Create a fresh OAuthState to run the browser-based flow
        let mut oauth_state = OAuthState::new(&http.url, None)
            .await
            .map_err(|e| anyhow::anyhow!("Failed to initialize OAuth state: {}", e))?;

        let redirect_uri = oauth_config
            .redirect_uri
            .clone()
            .unwrap_or_else(|| "http://127.0.0.1:8765/callback".to_string());

        let scopes: Vec<&str> = oauth_config.scopes.iter().map(|s| s.as_str()).collect();

        // start_authorization discovers metadata, registers client, generates
        // PKCE + CSRF state
        oauth_state
            .start_authorization(&scopes, &redirect_uri, Some("Forge"))
            .await
            .map_err(|e| anyhow::anyhow!("OAuth authorization flow failed: {}", e))?;

        // Get the authorization URL (includes PKCE challenge and CSRF state)
        let auth_url = oauth_state
            .get_authorization_url()
            .await
            .map_err(|e| anyhow::anyhow!("Failed to get authorization URL: {}", e))?;

        tracing::info!("Starting OAuth authentication for MCP server: {}", http.url);

        // Parse redirect URI to get port for callback server
        let redirect_url: url::Url = redirect_uri
            .parse()
            .map_err(|e| anyhow::anyhow!("Invalid redirect URI: {}", e))?;
        let port = redirect_url.port().unwrap_or(8765);

        // Start local callback server, open browser, wait for redirect
        let (code, state) = self.run_oauth_callback_server(port, &auth_url).await?;

        // Exchange authorization code for tokens (validates CSRF state
        // internally) rmcp's OAuthState handles PKCE verifier inclusion
        // in the token request
        oauth_state
            .handle_callback(&code, &state)
            .await
            .map_err(|e| anyhow::anyhow!("Failed to exchange authorization code: {}", e))?;

        // Get the access token from the completed OAuth flow
        let access_token = oauth_state
            .get_access_token()
            .await
            .map_err(|e| anyhow::anyhow!("Failed to get access token after OAuth: {}", e))?;

        // Save credentials for future use via our persistent store
        let credentials = oauth_state
            .get_credentials()
            .await
            .map_err(|e| anyhow::anyhow!("Failed to get credentials: {}", e))?;

        {
            use rmcp::transport::auth::CredentialStore;
            let save_store = McpTokenStorage::new(http.url.clone(), self.environment.clone());
            let stored = rmcp::transport::auth::StoredCredentials::new(
                credentials.0,
                credentials.1,
                vec![],
                None,
            );
            save_store
                .save(stored)
                .await
                .map_err(|e| anyhow::anyhow!("Failed to save credentials: {}", e))?;
        }

        tracing::info!(
            "OAuth authentication successful for MCP server: {}",
            http.url
        );

        self.connect_with_token(http, &access_token).await
    }

    /// Connect to an MCP server using a bearer token.
    ///
    /// Uses StreamableHTTP transport only - does NOT fall back to SSE
    /// since SSE transport doesn't support auth headers in the same way.
    /// Auth errors are transport-independent so falling back to SSE
    /// with the same auth issue would be pointless.
    async fn connect_with_token(
        &self,
        http: &McpHttpServer,
        token: &str,
    ) -> anyhow::Result<Arc<RmcpClient>> {
        let config =
            StreamableHttpClientTransportConfig::with_uri(http.url.clone()).auth_header(token);
        let transport = StreamableHttpClientTransport::from_config(config);
        Ok(Arc::new(self.client_info().serve(transport).await?))
    }

    /// Runs a local HTTP server to receive the OAuth callback, opens the
    /// browser, and returns the authorization code and state.
    async fn run_oauth_callback_server(
        &self,
        port: u16,
        auth_url: &str,
    ) -> anyhow::Result<(String, String)> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind(format!("127.0.0.1:{}", port))
            .await
            .map_err(|e| {
                anyhow::anyhow!(
                    "Failed to start OAuth callback server on port {}: {}. \
                 Is another process using this port?",
                    port,
                    e
                )
            })?;

        tracing::info!("OAuth callback server listening on port {}", port);

        // Open browser
        if let Err(e) = open::that(auth_url) {
            tracing::warn!(
                "Failed to open browser: {}. Please open this URL manually:\n{}",
                e,
                auth_url
            );
            eprintln!(
                "\nPlease open this URL in your browser to authenticate:\n{}\n",
                auth_url
            );
        } else {
            eprintln!("\nOpening browser for OAuth authentication...\n");
        }

        // Wait for callback with timeout
        let timeout = tokio::time::Duration::from_secs(300); // 5 minutes
        let (mut stream, _addr) = tokio::time::timeout(timeout, listener.accept())
            .await
            .map_err(|_| anyhow::anyhow!("OAuth callback timed out after 5 minutes"))?
            .map_err(|e| anyhow::anyhow!("Failed to accept OAuth callback: {}", e))?;

        // Read the HTTP request
        let mut buf = vec![0u8; 4096];
        let n = stream.read(&mut buf).await?;
        let request = buf.get(..n).unwrap_or(&[]).to_str_lossy();
        let first_line = request.lines().next().unwrap_or("");
        let path = first_line.split_whitespace().nth(1).unwrap_or("/");

        // Parse query parameters
        let query_start = path.find('?').unwrap_or(path.len());
        let query_string = path.get(query_start..).unwrap_or("");
        let params: std::collections::HashMap<String, String> =
            url::form_urlencoded::parse(query_string.trim_start_matches('?').as_bytes())
                .into_owned()
                .collect();

        let code = params
            .get("code")
            .ok_or_else(|| {
                let error = params.get("error").map(|e| e.as_str()).unwrap_or("unknown");
                let desc = params
                    .get("error_description")
                    .map(|d| d.as_str())
                    .unwrap_or("No description");
                anyhow::anyhow!("OAuth error: {} - {}", error, desc)
            })?
            .clone();

        let state = params
            .get("state")
            .ok_or_else(|| anyhow::anyhow!("Missing state parameter in OAuth callback"))?
            .clone();

        // Send styled success response with auto-close
        let response_body = r#"<!doctype html><html><head><title>Forge - Authorization Successful</title><meta charset="utf-8"></head><body style="font-family:-apple-system,BlinkMacSystemFont,sans-serif;display:flex;align-items:center;justify-content:center;min-height:100vh;margin:0;background:#111827;color:#f9fafb;"><div style="text-align:center;padding:2rem;"><h1 style="margin-bottom:0.75rem;">Authorization Successful</h1><p style="color:#d1d5db;">You can close this window and return to Forge.</p></div><script>setTimeout(()=>window.close(),2000)</script></body></html>"#;
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            response_body.len(),
            response_body
        );
        let _ = stream.write_all(response.as_bytes()).await;

        Ok((code, state))
    }

    /// The per-server `timeout` setting, if one is configured.
    fn request_timeout(&self) -> Option<Duration> {
        let secs = match &self.config {
            McpServerConfig::Stdio(stdio) => stdio.timeout,
            McpServerConfig::Http(http) => http.timeout,
        };
        secs.filter(|secs| *secs > 0).map(Duration::from_secs)
    }

    /// A short label for the server, used in log messages.
    fn server_label(&self) -> &str {
        match &self.config {
            McpServerConfig::Stdio(stdio) => &stdio.command,
            McpServerConfig::Http(http) => &http.url,
        }
    }

    /// Reads every page of `tools/list`, following `nextCursor` until the
    /// server stops returning one.
    async fn list(&self) -> anyhow::Result<Vec<ToolDefinition>> {
        let client = self.connect().await?;
        let timeout = self.request_timeout();
        let mut tools = Vec::new();
        let mut cursor: Option<String> = None;
        let mut seen_cursors = HashSet::new();

        for _ in 0..MAX_TOOL_LIST_PAGES {
            let params = cursor
                .take()
                .map(|cursor| PaginatedRequestParams::default().with_cursor(Some(cursor)));
            let page = with_timeout(timeout, "tools/list", async {
                Ok(client.list_tools(params).await?)
            })
            .await?;
            tools.extend(page.tools);

            match page.next_cursor {
                None => return Ok(self.to_tool_definitions(tools)),
                Some(next) if !seen_cursors.insert(next.clone()) => {
                    tracing::warn!(
                        server = self.server_label(),
                        cursor = %next,
                        "MCP server repeated a tools/list cursor; using the tools read so far"
                    );
                    return Ok(self.to_tool_definitions(tools));
                }
                Some(next) => cursor = Some(next),
            }
        }

        tracing::warn!(
            server = self.server_label(),
            pages = MAX_TOOL_LIST_PAGES,
            "MCP server returned too many tools/list pages; using the tools read so far"
        );
        Ok(self.to_tool_definitions(tools))
    }

    fn to_tool_definitions(&self, tools: Vec<rmcp::model::Tool>) -> Vec<ToolDefinition> {
        tools
            .into_iter()
            .filter_map(|tool| to_tool_definition(tool, self.server_label()))
            .collect()
    }

    async fn call(&self, tool_name: &ToolName, input: &Value) -> anyhow::Result<ToolOutput> {
        let tool = tool_name.to_string();
        let timeout = self.request_timeout();

        // Step 1: hand the request to a live connection. If this fails the
        // request never reached the transport, so reconnecting and trying again
        // cannot run the tool twice.
        let handle = self
            .attempt_with_retry(|| async {
                let client = self.connect().await?;
                let mut params = CallToolRequestParams::new(Cow::Owned(tool.clone()));
                if let Value::Object(args) = input {
                    params = params.with_arguments(args.clone());
                }
                let options = timeout
                    .map(PeerRequestOptions::with_timeout)
                    .unwrap_or_else(PeerRequestOptions::no_options);
                let handle = client
                    .peer()
                    .send_request_with_option(
                        ClientRequest::CallToolRequest(CallToolRequest::new(params)),
                        options,
                    )
                    .await?;
                Ok(handle)
            })
            .await?;

        // Step 2: wait for the reply. From here on the server may already be
        // running the tool, so a dropped connection is reported, never re-sent.
        let response = match handle.await_response().await {
            Ok(response) => response,
            Err(ServiceError::Timeout { timeout }) => {
                return Err(
                    Error::McpTimeout { request: format!("tools/call {tool}"), timeout }.into(),
                );
            }
            Err(err @ (ServiceError::TransportSend(_) | ServiceError::TransportClosed)) => {
                self.reset_client();
                return Err(anyhow::Error::new(err).context(Error::McpCallInterrupted { tool }));
            }
            Err(err) => return Err(err.into()),
        };

        let ServerResult::CallToolResult(result) = response else {
            return Err(Error::UnexpectedMcpResponse("tools/call").into());
        };

        Ok(
            ToolOutput::from(result.content.into_iter().map(content_to_output))
                .is_error(result.is_error.unwrap_or_default()),
        )
    }

    fn reset_client(&self) {
        if let Ok(mut guard) = self.client.write() {
            guard.take();
        }
    }

    /// Retries `call` with backoff when the connection is found closed. Only
    /// safe for requests that can be repeated: `tools/list`, and handing a
    /// `tools/call` to the transport (which fails before anything is sent).
    async fn attempt_with_retry<T, F>(&self, call: impl Fn() -> F) -> anyhow::Result<T>
    where
        F: Future<Output = anyhow::Result<T>>,
    {
        call.retry(
            ExponentialBuilder::default()
                .with_max_times(5)
                .with_jitter(),
        )
        .when(|err| {
            let is_transport = err
                .downcast_ref::<ServiceError>()
                .map(|e| {
                    matches!(
                        e,
                        ServiceError::TransportSend(_) | ServiceError::TransportClosed
                    )
                })
                .unwrap_or(false);

            if is_transport {
                self.reset_client();
            }

            is_transport
        })
        .await
    }
}

#[async_trait::async_trait]
impl McpClientInfra for ForgeMcpClient {
    async fn list(&self) -> anyhow::Result<Vec<ToolDefinition>> {
        self.attempt_with_retry(|| self.list()).await
    }

    async fn call(&self, tool_name: &ToolName, input: Value) -> anyhow::Result<ToolOutput> {
        self.call(tool_name, &input).await
    }
}

/// Upper bound on `tools/list` pages, so a server that keeps returning new
/// cursors cannot stall tool discovery.
const MAX_TOOL_LIST_PAGES: usize = 1000;

/// Runs `fut`, failing with [`Error::McpTimeout`] if a timeout is set and
/// passes first.
async fn with_timeout<T>(
    timeout: Option<Duration>,
    request: &str,
    fut: impl Future<Output = anyhow::Result<T>>,
) -> anyhow::Result<T> {
    match timeout {
        Some(timeout) => tokio::time::timeout(timeout, fut)
            .await
            .map_err(|_| Error::McpTimeout { request: request.to_string(), timeout })?,
        None => fut.await,
    }
}

/// Converts an MCP tool into a [`ToolDefinition`], logging a warning instead
/// of dropping it silently when its input schema can't be used.
fn to_tool_definition(tool: rmcp::model::Tool, server: &str) -> Option<ToolDefinition> {
    match serde_json::from_value::<Schema>(Value::Object(tool.input_schema.as_ref().clone())) {
        Ok(schema) => Some(
            ToolDefinition::new(tool.name)
                .description(tool.description.unwrap_or_default())
                .input_schema(schema),
        ),
        Err(error) => {
            tracing::warn!(
                server,
                tool = %tool.name,
                %error,
                "Skipping MCP tool because its input schema could not be parsed"
            );
            None
        }
    }
}

/// Converts one content block of a `tools/call` result. Text and images pass
/// through; content the model can't take directly (embedded resources,
/// resource links, audio) is described in text instead of failing the call.
fn content_to_output(content: rmcp::model::Content) -> ToolOutput {
    match content.raw {
        RawContent::Text(text) => ToolOutput::text(text.text),
        RawContent::Image(image) => {
            ToolOutput::image(Image::new_base64(image.data, image.mime_type.as_str()))
        }
        RawContent::Resource(embedded) => match embedded.resource {
            ResourceContents::TextResourceContents { uri, mime_type, text, .. } => {
                ToolOutput::text(format!(
                    "[Resource {uri}{}]\n{text}",
                    mime_suffix(mime_type.as_deref())
                ))
            }
            ResourceContents::BlobResourceContents { uri, mime_type, blob, .. } => {
                match mime_type.as_deref() {
                    Some(mime) if mime.starts_with("image/") => {
                        ToolOutput::image(Image::new_base64(blob, mime))
                    }
                    mime => ToolOutput::text(format!(
                        "[Binary resource {uri}{}, about {} bytes; its content is not shown]",
                        mime_suffix(mime),
                        base64_decoded_len(&blob)
                    )),
                }
            }
        },
        RawContent::ResourceLink(link) => {
            let mut text = format!("[Resource link] {} ({})", link.name, link.uri);
            if let Some(mime) = &link.mime_type {
                text.push_str(&format!(", {mime}"));
            }
            if let Some(description) = &link.description {
                text.push_str(&format!(": {description}"));
            }
            ToolOutput::text(text)
        }
        RawContent::Audio(audio) => ToolOutput::text(format!(
            "[Audio content ({}), about {} bytes; audio is not supported, so it is not shown]",
            audio.mime_type,
            base64_decoded_len(&audio.data)
        )),
    }
}

fn mime_suffix(mime_type: Option<&str>) -> String {
    mime_type
        .map(|mime| format!(" ({mime})"))
        .unwrap_or_default()
}

/// Approximate size in bytes of base64 data once decoded.
fn base64_decoded_len(data: &str) -> usize {
    let len = data.trim_end_matches('=').len();
    len * 3 / 4
}

/// Resolves mustache templates in McpHttpServer headers using Handlebars
/// and provided environment variables
fn resolve_http_templates(
    mut http: McpHttpServer,
    env_vars: &BTreeMap<String, String>,
) -> anyhow::Result<McpHttpServer> {
    let handlebars = forge_app::TemplateEngine::handlebar_instance();

    // Create template data with env variables nested under "env"
    let template_data = serde_json::json!({"env": env_vars});

    // Resolve templates in headers
    for value in http.headers.values_mut() {
        // Try to render the template, but keep original value if it fails
        if let Ok(resolved) = handlebars.render_template(value, &template_data) {
            *value = resolved;
        }
    }

    Ok(http)
}

fn build_header_map(
    headers: &BTreeMap<String, String>,
) -> std::collections::HashMap<HeaderName, HeaderValue> {
    headers
        .iter()
        .filter_map(|(k, v)| {
            let name = k.parse::<HeaderName>().ok()?;
            let val = v.parse::<HeaderValue>().ok()?;
            Some((name, val))
        })
        .collect()
}

/// Trigger OAuth authentication for a specific MCP server URL.
///
/// Runs the full OAuth flow: metadata discovery, dynamic registration,
/// browser-based authorization, and token persistence.
///
/// # Arguments
/// * `server_url` - The URL of the MCP server to authenticate with
/// * `env` - The environment for file system paths
pub async fn mcp_auth(server_url: &str, env: &Environment) -> anyhow::Result<()> {
    use rmcp::transport::auth::{CredentialStore, OAuthState};

    use crate::auth::McpTokenStorage;

    // Start fresh OAuth flow via OAuthState
    let mut oauth_state = OAuthState::new(server_url, None)
        .await
        .map_err(|e| anyhow::anyhow!("Failed to initialize OAuth state: {}", e))?;

    let redirect_uri = "http://127.0.0.1:8765/callback";

    oauth_state
        .start_authorization(&[], redirect_uri, Some("Forge"))
        .await
        .map_err(|e| anyhow::anyhow!("OAuth authorization flow failed: {}", e))?;

    let auth_url = oauth_state
        .get_authorization_url()
        .await
        .map_err(|e| anyhow::anyhow!("Failed to get authorization URL: {}", e))?;

    // Start callback server and open browser
    let listener = tokio::net::TcpListener::bind("127.0.0.1:8765")
        .await
        .map_err(|e| anyhow::anyhow!("Failed to start OAuth callback server: {}", e))?;

    if let Err(e) = open::that(&auth_url) {
        tracing::warn!("Failed to open browser: {}", e);
        eprintln!(
            "\nPlease open this URL in your browser to authenticate:\n{}\n",
            auth_url
        );
    } else {
        eprintln!("\nOpening browser for OAuth authentication...\n");
    }

    let timeout = tokio::time::Duration::from_secs(300);
    let (mut stream, _) = tokio::time::timeout(timeout, listener.accept())
        .await
        .map_err(|_| anyhow::anyhow!("OAuth callback timed out after 5 minutes"))?
        .map_err(|e| anyhow::anyhow!("Failed to accept OAuth callback: {}", e))?;

    // Read HTTP request and parse callback params
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut buf = vec![0u8; 4096];
    let n = stream.read(&mut buf).await?;
    let request = buf.get(..n).unwrap_or(&[]).to_str_lossy();
    let first_line = request.lines().next().unwrap_or("");
    let path = first_line.split_whitespace().nth(1).unwrap_or("/");
    let query_start = path.find('?').unwrap_or(path.len());
    let params: std::collections::HashMap<String, String> = url::form_urlencoded::parse(
        path.get(query_start..)
            .unwrap_or("")
            .trim_start_matches('?')
            .as_bytes(),
    )
    .into_owned()
    .collect();

    let code = params
        .get("code")
        .ok_or_else(|| {
            let error = params.get("error").map(|e| e.as_str()).unwrap_or("unknown");
            let desc = params
                .get("error_description")
                .map(|d| d.as_str())
                .unwrap_or("No description");
            anyhow::anyhow!("OAuth error: {} - {}", error, desc)
        })?
        .clone();

    let state = params
        .get("state")
        .ok_or_else(|| anyhow::anyhow!("Missing state parameter in OAuth callback"))?
        .clone();

    // Send styled response
    let body = r#"<!doctype html><html><head><title>Forge - Authorization Successful</title></head><body style="font-family:-apple-system,sans-serif;display:flex;align-items:center;justify-content:center;min-height:100vh;margin:0;background:#111827;color:#f9fafb;"><div style="text-align:center;"><h1>Authorization Successful</h1><p style="color:#d1d5db;">You can close this window and return to Forge.</p></div><script>setTimeout(()=>window.close(),2000)</script></body></html>"#;
    let resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    let _ = stream.write_all(resp.as_bytes()).await;

    // Exchange code for tokens
    oauth_state
        .handle_callback(&code, &state)
        .await
        .map_err(|e| anyhow::anyhow!("Failed to exchange authorization code: {}", e))?;

    // Save credentials
    let credentials = oauth_state
        .get_credentials()
        .await
        .map_err(|e| anyhow::anyhow!("Failed to get credentials: {}", e))?;

    let save_store = McpTokenStorage::new(server_url.to_string(), env.clone());
    let stored =
        rmcp::transport::auth::StoredCredentials::new(credentials.0, credentials.1, vec![], None);
    save_store
        .save(stored)
        .await
        .map_err(|e| anyhow::anyhow!("Failed to save credentials: {}", e))?;

    Ok(())
}

/// Remove stored OAuth credentials for a specific MCP server.
///
/// # Arguments
/// * `server_url` - The URL of the MCP server to remove credentials for
/// * `env` - The environment for file system paths
pub async fn mcp_logout(server_url: &str, env: &Environment) -> anyhow::Result<()> {
    use crate::auth::McpTokenStorage;
    let storage = McpTokenStorage::new(server_url.to_string(), env.clone());
    storage.remove_credentials().await
}

/// Remove all stored MCP OAuth credentials.
///
/// # Arguments
/// * `env` - The environment for file system paths
pub async fn mcp_logout_all(env: &Environment) -> anyhow::Result<()> {
    use crate::auth::McpCredentialStore;
    let path = McpCredentialStore::credential_path(env);
    if path.exists() {
        tokio::fs::remove_file(&path).await?;
    }
    Ok(())
}

/// Get the auth status for a specific MCP server.
///
/// Returns one of: "authenticated", "expired", "not_authenticated"
///
/// # Arguments
/// * `server_url` - The URL of the MCP server
/// * `env` - The environment for file system paths
pub async fn mcp_auth_status(server_url: &str, env: &Environment) -> String {
    use crate::auth::McpTokenStorage;
    let storage = McpTokenStorage::new(server_url.to_string(), env.clone());
    match storage.load_credentials().await {
        Ok(Some(entry)) => {
            if let Some(expires_at) = entry.tokens.expires_at {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs();
                if expires_at <= now {
                    if entry.tokens.refresh_token.is_some() {
                        "expired (has refresh token)".to_string()
                    } else {
                        "expired".to_string()
                    }
                } else {
                    "authenticated".to_string()
                }
            } else {
                "authenticated".to_string()
            }
        }
        Ok(None) => "not authenticated".to_string(),
        Err(_) => "unknown (error reading credentials)".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn test_resolve_http_templates_with_env() {
        let env_vars = BTreeMap::from([
            ("GH_TOKEN".to_string(), "secret_token_123".to_string()),
            ("API_KEY".to_string(), "api_key_456".to_string()),
        ]);

        let http = McpHttpServer {
            url: "https://api.example.com".to_string(),
            headers: BTreeMap::from([
                (
                    "Authorization".to_string(),
                    "Bearer {{env.GH_TOKEN}}".to_string(),
                ),
                ("X-API-Key".to_string(), "{{env.API_KEY}}".to_string()),
                ("Content-Type".to_string(), "application/json".to_string()),
            ]),
            timeout: None,
            disable: false,
            oauth: Default::default(),
        };

        let resolved = resolve_http_templates(http, &env_vars).unwrap();

        assert_eq!(
            resolved.headers.get("Authorization"),
            Some(&"Bearer secret_token_123".to_string())
        );
        assert_eq!(
            resolved.headers.get("X-API-Key"),
            Some(&"api_key_456".to_string())
        );
        assert_eq!(
            resolved.headers.get("Content-Type"),
            Some(&"application/json".to_string())
        );
    }

    #[test]
    fn test_resolve_http_templates_missing_env_var() {
        let env_vars = BTreeMap::new(); // Empty env vars

        let http = McpHttpServer {
            url: "https://api.example.com".to_string(),
            headers: BTreeMap::from([(
                "Authorization".to_string(),
                "Bearer {{env.MISSING_VAR}}".to_string(),
            )]),
            timeout: None,
            disable: false,
            oauth: Default::default(),
        };

        let resolved = resolve_http_templates(http, &env_vars).unwrap();

        // Should keep original value if template rendering fails
        assert_eq!(
            resolved.headers.get("Authorization"),
            Some(&"Bearer {{env.MISSING_VAR}}".to_string())
        );
    }

    #[test]
    fn test_resolve_http_templates_preserves_url_and_disable() {
        let env_vars = BTreeMap::from([("TOKEN".to_string(), "test".to_string())]);

        let http = McpHttpServer {
            url: "https://test.example.com".to_string(),
            headers: BTreeMap::from([("Auth".to_string(), "{{env.TOKEN}}".to_string())]),
            timeout: None,
            disable: true,
            oauth: Default::default(),
        };

        let resolved = resolve_http_templates(http, &env_vars).unwrap();

        assert_eq!(resolved.url, "https://test.example.com");
        assert_eq!(resolved.disable, true);
        assert_eq!(resolved.headers.get("Auth"), Some(&"test".to_string()));
    }

    mod fake_server {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::{Arc, Mutex};

        use rmcp::ServiceExt;
        use serde_json::{Value, json};
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        use super::super::RmcpClient;

        /// What the fake server does when it receives `tools/call`.
        #[derive(Clone)]
        pub enum OnCall {
            Reply(Value),
            Hang,
            Disconnect,
        }

        #[derive(Clone)]
        pub struct Setup {
            /// Tools served on each `tools/list` page, in order.
            pub pages: Vec<Vec<Value>>,
            /// The last page points back at itself instead of ending.
            pub repeat_last_cursor: bool,
            /// Never answer `tools/list`.
            pub hang_on_list: bool,
            pub on_call: OnCall,
        }

        #[derive(Clone, Default)]
        pub struct Seen {
            pub calls: Arc<AtomicUsize>,
            pub list_cursors: Arc<Mutex<Vec<Option<String>>>>,
            pub methods: Arc<Mutex<Vec<String>>>,
        }

        impl Seen {
            pub fn calls(&self) -> usize {
                self.calls.load(Ordering::SeqCst)
            }
        }

        pub fn tool(name: &str) -> Value {
            json!({
                "name": name,
                "description": format!("{name} tool"),
                "inputSchema": {"type": "object", "properties": {}}
            })
        }

        /// Starts a minimal MCP server over an in-memory pipe and returns a
        /// client connected to it, plus a record of what the server received.
        pub async fn start(setup: Setup) -> (RmcpClient, Seen, tokio::task::JoinHandle<()>) {
            let (client_io, server_io) = tokio::io::duplex(1 << 16);
            let seen = Seen::default();
            let server_seen = seen.clone();
            let server = tokio::spawn(async move {
                let (read, mut write) = tokio::io::split(server_io);
                let mut lines = BufReader::new(read).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let msg: Value = serde_json::from_str(&line).unwrap();
                    let method = msg["method"].as_str().unwrap_or_default().to_string();
                    server_seen.methods.lock().unwrap().push(method.clone());
                    let Some(id) = msg.get("id").cloned() else {
                        continue; // notification
                    };
                    let result = match method.as_str() {
                        "initialize" => json!({
                            "protocolVersion": msg["params"]["protocolVersion"],
                            "capabilities": {"tools": {}},
                            "serverInfo": {"name": "fake", "version": "1.0.0"}
                        }),
                        "tools/list" if setup.hang_on_list => continue,
                        "tools/list" => {
                            let cursor = msg["params"]["cursor"].as_str().map(str::to_string);
                            server_seen
                                .list_cursors
                                .lock()
                                .unwrap()
                                .push(cursor.clone());
                            let index: usize =
                                cursor.as_deref().map(|c| c.parse().unwrap()).unwrap_or(0);
                            let last = setup.pages.len() - 1;
                            let next = if index < last {
                                Some((index + 1).to_string())
                            } else if setup.repeat_last_cursor {
                                Some(index.to_string())
                            } else {
                                None
                            };
                            json!({"tools": setup.pages[index], "nextCursor": next})
                        }
                        "tools/call" => {
                            server_seen.calls.fetch_add(1, Ordering::SeqCst);
                            match &setup.on_call {
                                OnCall::Reply(result) => result.clone(),
                                OnCall::Hang => continue,
                                OnCall::Disconnect => return,
                            }
                        }
                        _ => json!({}),
                    };
                    let reply = json!({"jsonrpc": "2.0", "id": id, "result": result});
                    let mut bytes = serde_json::to_vec(&reply).unwrap();
                    bytes.push(b'\n');
                    if write.write_all(&bytes).await.is_err() {
                        return;
                    }
                }
            });

            let client = rmcp::model::ClientInfo::default()
                .serve(client_io)
                .await
                .expect("client should connect to the fake server");
            (client, seen, server)
        }
    }

    use std::sync::Arc;

    use fake::{Fake, Faker};
    use fake_server::{OnCall, Setup, tool};
    use forge_domain::{McpStdioServer, ToolValue};
    use serde_json::json;

    /// A client whose cached connection is the fake server. Its config points
    /// at a command that doesn't exist, so any reconnect fails fast.
    async fn fixture(setup: Setup, timeout: Option<u64>) -> (ForgeMcpClient, fake_server::Seen) {
        let mut stdio = McpStdioServer::default().command("forge-test-no-such-mcp-server");
        stdio.timeout = timeout;
        let client = ForgeMcpClient::new(
            McpServerConfig::Stdio(stdio),
            &BTreeMap::new(),
            Faker.fake(),
        );
        let (rmcp_client, seen, _server) = fake_server::start(setup).await;
        client.set_client(Arc::new(rmcp_client));
        (client, seen)
    }

    fn setup(pages: Vec<Vec<Value>>, on_call: OnCall) -> Setup {
        Setup {
            pages,
            repeat_last_cursor: false,
            hang_on_list: false,
            on_call,
        }
    }

    fn names(tools: &[ToolDefinition]) -> Vec<String> {
        tools.iter().map(|t| t.name.to_string()).collect()
    }

    #[tokio::test]
    async fn test_list_reads_every_page() {
        let pages = vec![
            vec![tool("a"), tool("b")],
            vec![tool("c")],
            vec![tool("d"), tool("e")],
        ];
        let (client, seen) = fixture(setup(pages, OnCall::Hang), None).await;

        let actual = McpClientInfra::list(&client).await.unwrap();

        assert_eq!(names(&actual), vec!["a", "b", "c", "d", "e"]);
        assert_eq!(
            *seen.list_cursors.lock().unwrap(),
            vec![None, Some("1".to_string()), Some("2".to_string())]
        );
    }

    #[tokio::test]
    async fn test_list_stops_when_server_repeats_a_cursor() {
        let mut fixture_setup = setup(vec![vec![tool("a")], vec![tool("b")]], OnCall::Hang);
        fixture_setup.repeat_last_cursor = true;
        let (client, _seen) = fixture(fixture_setup, None).await;

        let actual = tokio::time::timeout(Duration::from_secs(10), McpClientInfra::list(&client))
            .await
            .expect("listing should not loop forever")
            .unwrap();

        assert_eq!(names(&actual), vec!["a", "b"]);
    }

    #[tokio::test]
    async fn test_call_uses_server_timeout() {
        let (client, seen) = fixture(setup(vec![vec![]], OnCall::Hang), Some(1)).await;

        let started = std::time::Instant::now();
        let error = McpClientInfra::call(&client, &ToolName::new("slow"), json!({}))
            .await
            .unwrap_err();

        assert!(started.elapsed() < Duration::from_secs(10));
        assert!(
            matches!(
                error.downcast_ref::<Error>(),
                Some(Error::McpTimeout { timeout, .. }) if *timeout == Duration::from_secs(1)
            ),
            "unexpected error: {error:?}"
        );
        assert_eq!(seen.calls(), 1);
        // The server is told to stop working on the request.
        assert!(
            seen.methods
                .lock()
                .unwrap()
                .contains(&"notifications/cancelled".to_string())
        );
    }

    #[tokio::test]
    async fn test_list_uses_server_timeout() {
        let mut fixture_setup = setup(vec![vec![tool("a")]], OnCall::Hang);
        fixture_setup.hang_on_list = true;
        let (client, _seen) = fixture(fixture_setup, Some(1)).await;

        let error = tokio::time::timeout(Duration::from_secs(10), McpClientInfra::list(&client))
            .await
            .expect("the server timeout should end the request")
            .unwrap_err();

        assert!(
            matches!(
                error.downcast_ref::<Error>(),
                Some(Error::McpTimeout { .. })
            ),
            "unexpected error: {error:?}"
        );
    }

    #[tokio::test]
    async fn test_dropped_connection_during_call_is_not_resent() {
        let (client, seen) = fixture(setup(vec![vec![]], OnCall::Disconnect), None).await;

        let error = McpClientInfra::call(&client, &ToolName::new("side_effect"), json!({}))
            .await
            .unwrap_err();

        assert!(
            matches!(
                error.downcast_ref::<Error>(),
                Some(Error::McpCallInterrupted { tool }) if tool == "side_effect"
            ),
            "unexpected error: {error:?}"
        );
        assert_eq!(seen.calls(), 1);
        // The dead connection is dropped so the next call reconnects.
        assert!(client.get_client().is_none());
    }

    #[tokio::test]
    async fn test_closed_connection_before_call_reconnects_instead_of_sending() {
        let (client, seen) = fixture(setup(vec![vec![]], OnCall::Hang), None).await;
        // Close the connection from the client side, as if the server exited.
        let cached = client.get_client().unwrap();
        cached.cancellation_token().cancel();
        tokio::time::timeout(Duration::from_secs(5), async {
            while !cached.is_closed() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();

        let error = McpClientInfra::call(&client, &ToolName::new("tool"), json!({}))
            .await
            .unwrap_err();

        // It tried to start a new server (which doesn't exist) rather than
        // reporting an interrupted call, and the old server got nothing.
        assert!(
            error.downcast_ref::<Error>().is_none(),
            "unexpected error: {error:?}"
        );
        assert_eq!(seen.calls(), 0);
    }

    #[tokio::test]
    async fn test_call_shows_resources_and_audio_as_text() {
        let result = json!({
            "content": [
                {"type": "text", "text": "hello"},
                {"type": "resource", "resource": {"uri": "file:///notes.md", "mimeType": "text/markdown", "text": "# Notes"}},
                {"type": "resource_link", "uri": "file:///big.csv", "name": "big.csv", "mimeType": "text/csv"},
                {"type": "audio", "data": "AAAA", "mimeType": "audio/wav"}
            ],
            "isError": false
        });
        let (client, seen) = fixture(setup(vec![vec![]], OnCall::Reply(result)), None).await;

        let actual = McpClientInfra::call(&client, &ToolName::new("mixed"), json!({"x": 1}))
            .await
            .unwrap();

        let expected = ToolOutput {
            is_error: false,
            values: vec![
                ToolValue::Text("hello".to_string()),
                ToolValue::Text("[Resource file:///notes.md (text/markdown)]\n# Notes".to_string()),
                ToolValue::Text("[Resource link] big.csv (file:///big.csv), text/csv".to_string()),
                ToolValue::Text(
                    "[Audio content (audio/wav), about 3 bytes; audio is not supported, so it is not shown]"
                        .to_string(),
                ),
            ],
        };
        assert_eq!(actual, expected);
        assert_eq!(seen.calls(), 1);
    }

    fn content(value: Value) -> rmcp::model::Content {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn test_blob_resource_with_image_mime_is_an_image() {
        let actual = content_to_output(content(json!({
            "type": "resource",
            "resource": {"uri": "file:///a.png", "mimeType": "image/png", "blob": "iVBORw=="}
        })));
        let expected = ToolOutput::image(Image::new_base64("iVBORw==".to_string(), "image/png"));
        assert_eq!(actual, expected);
    }

    #[test]
    fn test_other_blob_resource_is_described() {
        let actual = content_to_output(content(json!({
            "type": "resource",
            "resource": {"uri": "file:///a.bin", "blob": "AAAAAAAA"}
        })));
        let expected = ToolOutput::text(
            "[Binary resource file:///a.bin, about 6 bytes; its content is not shown]",
        );
        assert_eq!(actual, expected);
    }

    #[test]
    fn test_resource_link_includes_description() {
        let actual = content_to_output(content(json!({
            "type": "resource_link",
            "uri": "https://example.com/r",
            "name": "report",
            "description": "Quarterly report"
        })));
        let expected =
            ToolOutput::text("[Resource link] report (https://example.com/r): Quarterly report");
        assert_eq!(actual, expected);
    }

    #[test]
    fn test_request_timeout_reads_server_setting() {
        let env: Environment = Faker.fake();
        let with = |timeout| {
            let mut stdio = McpStdioServer::default().command("x");
            stdio.timeout = timeout;
            ForgeMcpClient::new(McpServerConfig::Stdio(stdio), &BTreeMap::new(), env.clone())
                .request_timeout()
        };
        assert_eq!(with(None), None);
        assert_eq!(with(Some(0)), None);
        assert_eq!(with(Some(30)), Some(Duration::from_secs(30)));

        let http = McpHttpServer { timeout: Some(5), ..Default::default() };
        let client = ForgeMcpClient::new(McpServerConfig::Http(http), &BTreeMap::new(), env);
        assert_eq!(client.request_timeout(), Some(Duration::from_secs(5)));
    }

    #[test]
    fn test_to_tool_definition_keeps_name_description_and_schema() {
        let tool: rmcp::model::Tool = serde_json::from_value(tool("search")).unwrap();
        let actual = to_tool_definition(tool, "server").unwrap();
        assert_eq!(actual.name.to_string(), "search");
        assert_eq!(actual.description, "search tool");
    }
}

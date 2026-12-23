use std::collections::HashMap;

use anyhow::Context as _;
use async_openai::types::responses as oai;
use forge_app::domain::{Context as ChatContext, ContextMessage, MessagePhase, Role, ToolChoice};
use forge_app::utils::enforce_strict_schema;
use forge_domain::{Effort, ReasoningConfig, ReasoningFull, ServiceTier};

use crate::provider::FromDomain;

/// Converts domain MessagePhase to OpenAI MessagePhase
fn to_oai_phase(phase: MessagePhase) -> oai::MessagePhase {
    match phase {
        MessagePhase::Commentary => oai::MessagePhase::Commentary,
        MessagePhase::FinalAnswer => oai::MessagePhase::FinalAnswer,
    }
}

/// Groups reasoning details by their ID and builds OpenAI `ReasoningItem`
/// input items.
///
/// Following the reference implementation, each reasoning output item is
/// identified by an `id`. When replaying multi-turn conversations with
/// `store=false`, we must reconstruct the `ReasoningItem` with both:
/// - `encrypted_content` from `reasoning.encrypted` details
/// - `summary` parts from `reasoning.summary` details
///
/// Details sharing the same ID are merged into a single `ReasoningItem`.
/// Details without an ID or with empty encrypted content are skipped.
fn map_reasoning_details_to_input_items(
    reasoning_details: Vec<ReasoningFull>,
) -> Vec<oai::InputItem> {
    // Group all details by ID so we can merge encrypted + summary for each
    // reasoning item.
    let mut grouped: HashMap<String, (Option<String>, Vec<String>)> = HashMap::new();
    // Track insertion order so output is deterministic.
    let mut order: Vec<String> = Vec::new();

    for detail in reasoning_details {
        let id = match detail.id {
            Some(ref id) if !id.is_empty() => id.clone(),
            _ => continue,
        };

        let entry = grouped.entry(id.clone()).or_insert_with(|| {
            order.push(id.clone());
            (None, Vec::new())
        });

        match detail.type_of.as_deref() {
            Some("reasoning.encrypted") => {
                if let Some(data) = detail.data
                    && !data.is_empty()
                {
                    entry.0 = Some(data);
                }
            }
            Some("reasoning.summary") => {
                if let Some(text) = detail.text
                    && !text.is_empty()
                {
                    entry.1.push(text);
                }
            }
            _ => {}
        }
    }

    order
        .into_iter()
        .filter_map(|id| {
            let (encrypted_content, summary_texts) = grouped.remove(&id)?;

            // Must have encrypted content to be a valid reasoning replay item
            let encrypted_content = encrypted_content?;

            let summary: Vec<oai::SummaryPart> = summary_texts
                .into_iter()
                .map(|text| oai::SummaryPart::SummaryText(oai::SummaryTextContent { text }))
                .collect();

            Some(oai::InputItem::Item(oai::Item::Reasoning(
                oai::ReasoningItem {
                    id: Some(id),
                    summary,
                    content: None,
                    encrypted_content: Some(encrypted_content),
                    status: None,
                },
            )))
        })
        .collect()
}

impl FromDomain<ToolChoice> for oai::ToolChoiceParam {
    fn from_domain(choice: ToolChoice) -> anyhow::Result<Self> {
        Ok(match choice {
            ToolChoice::None => oai::ToolChoiceParam::Mode(oai::ToolChoiceOptions::None),
            ToolChoice::Auto => oai::ToolChoiceParam::Mode(oai::ToolChoiceOptions::Auto),
            ToolChoice::Required => oai::ToolChoiceParam::Mode(oai::ToolChoiceOptions::Required),
            ToolChoice::Call(name) => {
                oai::ToolChoiceParam::Function(oai::ToolChoiceFunction { name: name.to_string() })
            }
        })
    }
}

/// Converts domain ReasoningConfig to OpenAI Reasoning configuration
impl FromDomain<ReasoningConfig> for oai::Reasoning {
    fn from_domain(config: ReasoningConfig) -> anyhow::Result<Self> {
        let mut builder = oai::ReasoningArgs::default();

        // Map effort level
        if let Some(effort) = config.effort {
            let oai_effort = match effort {
                Effort::None => oai::ReasoningEffort::None,
                Effort::Minimal => oai::ReasoningEffort::Minimal,
                Effort::Low => oai::ReasoningEffort::Low,
                Effort::Medium => oai::ReasoningEffort::Medium,
                Effort::High => oai::ReasoningEffort::High,
                // The pinned SDK stops at xhigh. The wire adapter restores
                // max for compatible OpenAI models.
                Effort::Persistent => return builder.build().map_err(Into::into),
                Effort::XHigh | Effort::Max => oai::ReasoningEffort::Xhigh,
            };
            builder.effort(oai_effort);
        } else if config.enabled.unwrap_or(false) {
            // Default to Medium effort when enabled without explicit effort
            builder.effort(oai::ReasoningEffort::Medium);
        }

        // Map summary preference
        // Note: OpenAI's ReasoningSummary doesn't have a "disabled" option
        // When exclude=true, we use Concise to minimize the summary output
        if let Some(exclude) = config.exclude {
            let summary = if exclude {
                oai::ReasoningSummary::Concise
            } else {
                oai::ReasoningSummary::Detailed
            };
            builder.summary(summary);
        } else {
            // Default to Auto summary
            builder.summary(oai::ReasoningSummary::Auto);
        }

        // Note: max_tokens is not supported in the OpenAI Responses API's
        // ReasoningArgs It's controlled at the request level via
        // max_output_tokens

        builder.build().map_err(anyhow::Error::from)
    }
}

/// Returns true when any nested schema object explicitly allows arbitrary
/// properties via `additionalProperties: true`.
fn has_open_additional_properties(schema: &serde_json::Value) -> bool {
    match schema {
        serde_json::Value::Object(map) => {
            if map
                .get("additionalProperties")
                .and_then(|value| value.as_bool())
                .is_some_and(|value| value)
            {
                return true;
            }

            map.values().any(has_open_additional_properties)
        }
        serde_json::Value::Array(values) => values.iter().any(has_open_additional_properties),
        _ => false,
    }
}

/// Converts a schemars RootSchema into codex tool parameters with
/// OpenAI-compatible JSON Schema.
///
/// The Responses API performs strict JSON Schema validation for tools. When the
/// schema contains any nested `additionalProperties: true`, Forge disables tool
/// strictness for that tool so OpenAI can accept the open object shape.
/// Otherwise the schema is normalized in strict mode.
///
/// # Errors
/// Returns an error if schema serialization fails.
fn codex_tool_parameters(schema: &schemars::Schema) -> anyhow::Result<(serde_json::Value, bool)> {
    let mut params =
        serde_json::to_value(schema).with_context(|| "Failed to serialize tool schema")?;

    let is_strict = !has_open_additional_properties(&params);

    enforce_strict_schema(&mut params, is_strict);

    Ok((params, is_strict))
}

/// Converts Forge's domain-level Context into an async-openai Responses API
/// request.
///
/// Supported subset (first iteration):
/// - Text messages (system/user/assistant)
/// - Image messages (user)
/// - Assistant tool calls (full)
/// - Tool results
/// - tools + tool_choice
/// - max_tokens, temperature, top_p
impl FromDomain<ChatContext> for oai::CreateResponse {
    fn from_domain(context: ChatContext) -> anyhow::Result<Self> {
        Replay::default().build_request(context)
    }
}

// The SDK has no timing item variants. Keep their exact positions relative
// to typed user messages and function outputs until final serialization.
#[derive(Default)]
struct Replay(Vec<(usize, Vec<serde_json::Value>)>);

impl Replay {
    fn build_request(&mut self, context: ChatContext) -> anyhow::Result<oai::CreateResponse> {
        let persistent =
            context.reasoning.as_ref().and_then(|r| r.effort.as_ref()) == Some(&Effort::Persistent);
        let prompt_cache_key = context.conversation_id.as_ref().map(ToString::to_string);

        let mut instructions: Option<String> = None;
        let mut items: Vec<oai::InputItem> = Vec::new();

        // Stateless replay can discard the prefix covered by the latest
        // encrypted compaction item. Keep the request-level instructions.
        let checkpoint = persistent
            .then(|| context.latest_openai_compaction())
            .flatten();
        for (index, entry) in context.messages.into_iter().enumerate() {
            if checkpoint.is_some_and(|start| index < start)
                && !(instructions.is_none() && entry.has_role(Role::System))
            {
                continue;
            }
            match entry.message {
                ContextMessage::Text(message) => match message.role {
                    Role::System => {
                        if instructions.is_none() {
                            instructions = Some(message.content);
                        } else {
                            items.push(oai::InputItem::EasyMessage(oai::EasyInputMessage {
                                r#type: oai::MessageType::Message,
                                role: oai::Role::Developer,
                                content: oai::EasyInputContent::Text(message.content),
                                phase: None,
                            }));
                        }
                    }
                    Role::User => {
                        items.push(oai::InputItem::EasyMessage(oai::EasyInputMessage {
                            r#type: oai::MessageType::Message,
                            role: oai::Role::User,
                            content: oai::EasyInputContent::Text(message.content),
                            phase: None,
                        }));
                    }
                    Role::Assistant => {
                        if let Some(details) = message.reasoning_details {
                            if persistent
                                && let Some(raw) = details.iter().find(|d| d.is_openai_output())
                            {
                                let data =
                                    raw.data.as_deref().context("Missing persistent output")?;
                                let mut output: Vec<serde_json::Value> =
                                    serde_json::from_str(data)?;
                                let calls = output
                                    .iter()
                                    .filter(|i| i["type"] == "function_call")
                                    .map(|i| i["call_id"].as_str());
                                let expected = message
                                    .tool_calls
                                    .iter()
                                    .flatten()
                                    .map(|call| call.call_id.as_ref().map(|id| id.as_str()));
                                anyhow::ensure!(
                                    calls.eq(expected),
                                    "Persistent tool history has changed"
                                );
                                if checkpoint == Some(index)
                                    && let Some(offset) =
                                        output.iter().rposition(ReasoningFull::is_compaction_item)
                                {
                                    // Tool results follow the entire response.
                                    // Keep the group intact if pruning would
                                    // orphan one.
                                    if !output.iter().take(offset).any(|item| {
                                        item.get("type").is_some_and(|t| t == "function_call")
                                    }) {
                                        output.drain(..offset);
                                    }
                                }
                                self.0.push((items.len(), output));
                                continue;
                            }
                            items.extend(map_reasoning_details_to_input_items(details));
                        }

                        if !message.content.trim().is_empty() {
                            items.push(oai::InputItem::EasyMessage(oai::EasyInputMessage {
                                r#type: oai::MessageType::Message,
                                role: oai::Role::Assistant,
                                content: oai::EasyInputContent::Text(message.content),
                                phase: message.phase.map(to_oai_phase),
                            }));
                        }

                        if let Some(tool_calls) = message.tool_calls {
                            for call in tool_calls {
                                let call_id =
                                    call.call_id.as_ref().map(|id| id.as_str().to_string()).ok_or_else(
                                        || {
                                            anyhow::anyhow!(
                                                "Tool call is missing call_id; cannot be sent to Responses API"
                                            )
                                        },
                                    )?;

                                items.push(oai::InputItem::Item(oai::Item::FunctionCall(
                                    oai::FunctionToolCall {
                                        arguments: call.arguments.into_string(),
                                        call_id,
                                        name: call.name.to_string(),
                                        namespace: None,
                                        id: None,
                                        status: None,
                                    },
                                )));
                            }
                        }
                    }
                },
                ContextMessage::Tool(result) => {
                    let call_id = result
                        .call_id
                        .as_ref()
                        .map(|id| id.as_str().to_string())
                        .ok_or_else(|| {
                            anyhow::anyhow!(
                                "Tool result is missing call_id; cannot be sent to Responses API"
                            )
                        })?;

                    let output_json = serde_json::to_string(&result.output)
                        .with_context(|| "Failed to serialize tool output as JSON")?;

                    items.push(oai::InputItem::Item(oai::Item::FunctionCallOutput(
                        oai::FunctionCallOutputItemParam {
                            call_id,
                            output: oai::FunctionCallOutput::Text(output_json),
                            id: None,
                            status: None,
                        },
                    )));
                }
                ContextMessage::Image(img) => {
                    // Mirror the Chat Completions request path: represent image
                    // input as a user message with
                    // structured content.
                    items.push(oai::InputItem::EasyMessage(oai::EasyInputMessage {
                        r#type: oai::MessageType::Message,
                        role: oai::Role::User,
                        content: oai::EasyInputContent::ContentList(vec![
                            oai::InputContent::InputImage(oai::InputImageContent {
                                detail: oai::ImageDetail::Auto,
                                file_id: None,
                                image_url: Some(img.url().clone()),
                            }),
                        ]),
                        phase: None,
                    }));
                }
            }
        }

        let max_output_tokens = context
            .max_tokens
            .map(|tokens| u32::try_from(tokens).context("max_tokens must fit into u32"))
            .transpose()?;

        let tools = (!context.tools.is_empty())
            .then(|| {
                context
                    .tools
                    .into_iter()
                    .map(|tool| {
                        let (parameters, is_strict) = codex_tool_parameters(&tool.input_schema)?;

                        Ok(oai::Tool::Function(oai::FunctionTool {
                            name: tool.name.to_string(),
                            parameters: Some(parameters),
                            strict: Some(is_strict),
                            description: Some(tool.description),
                            defer_loading: None,
                        }))
                    })
                    .collect::<anyhow::Result<Vec<oai::Tool>>>()
            })
            .transpose()?;

        let tool_choice = context
            .tool_choice
            .map(oai::ToolChoiceParam::from_domain)
            .transpose()?;

        let mut builder = oai::CreateResponseArgs::default();
        builder.input(oai::InputParam::Items(items));

        if let Some(instructions) = instructions {
            builder.instructions(instructions);
        }

        if let Some(max_output_tokens) = max_output_tokens {
            builder.max_output_tokens(max_output_tokens);
        }

        if let Some(temperature) = context.temperature {
            builder.temperature(temperature.value());
        }

        // Some OpenAI Codex/"reasoning" models reject `top_p` entirely (even
        // when set to defaults). To avoid hard failures, we currently
        // omit it for the Responses API path.

        if let Some(tools) = tools {
            builder.tools(tools);
        }

        if let Some(tool_choice) = tool_choice {
            builder.tool_choice(tool_choice);
        }

        // Apply reasoning configuration if provided
        if let Some(reasoning) = context.reasoning {
            let reasoning_config = oai::Reasoning::from_domain(reasoning)?;
            builder.reasoning(reasoning_config);
        }

        // Apply service_tier configuration if provided
        if let Some(service_tier) = context.service_tier {
            let oai_tier = match service_tier {
                ServiceTier::Auto => oai::ServiceTier::Auto,
                ServiceTier::Default => oai::ServiceTier::Default,
                ServiceTier::Flex => oai::ServiceTier::Flex,
                ServiceTier::Priority => oai::ServiceTier::Priority,
                ServiceTier::Scale => oai::ServiceTier::Scale,
            };
            builder.service_tier(oai_tier);
        }

        if let Some(prompt_cache_key) = prompt_cache_key {
            builder.prompt_cache_key(prompt_cache_key);
        }

        let mut response = builder.build().map_err(anyhow::Error::from)?;

        response.stream = Some(true);

        // When reasoning is configured, request encrypted content so it can be
        // replayed in subsequent turns for stateless reasoning continuity.
        if response.reasoning.is_some() {
            let includes = response.include.get_or_insert_with(Vec::new);
            if !includes.contains(&oai::IncludeEnum::ReasoningEncryptedContent) {
                includes.push(oai::IncludeEnum::ReasoningEncryptedContent);
            }
        }

        Ok(response)
    }
}

/// Builds a direct OpenAI request, including fields missing from the pinned
/// SDK.
pub(super) fn openai_body(model: &str, context: ChatContext) -> anyhow::Result<Vec<u8>> {
    use serde_json::json;
    let effort = context.reasoning.as_ref().and_then(|r| r.effort.clone());
    let persistent = effort == Some(Effort::Persistent);
    anyhow::ensure!(
        !persistent || model == "gpt-6.3-astra",
        "Persistent reasoning requires gpt-6.3-astra"
    );
    let text = match &context.response_format {
        Some(forge_domain::ResponseFormat::JsonSchema(schema)) => {
            let name = schema.as_value()["title"]
                .as_str()
                .filter(|s| {
                    !s.is_empty()
                        && s.len() <= 64
                        && s.bytes()
                            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
                })
                .unwrap_or("response")
                .to_owned();
            let (schema, strict) = codex_tool_parameters(schema)?;
            Some(oai::ResponseTextParam {
                format: oai::TextResponseFormatConfiguration::JsonSchema(
                    oai::ResponseFormatJsonSchema {
                        name,
                        description: None,
                        schema,
                        strict: Some(strict),
                    },
                ),
                verbosity: None,
            })
        }
        _ => None,
    };
    // The API enforces a minimum threshold of 1,000 tokens.
    let threshold = context.compact_threshold.unwrap_or(100_000).max(1_000);
    let mut replay = Replay::default();
    let mut request = replay.build_request(context)?;
    request.model = Some(model.to_owned());
    request.text = text;
    request.store = Some(false);
    request.include = Some(vec![oai::IncludeEnum::ReasoningEncryptedContent]);
    if model.starts_with("gpt-6") {
        request.temperature = None;
        if let Some(reasoning) = &mut request.reasoning {
            match effort {
                Some(Effort::Minimal) => reasoning.effort = Some(oai::ReasoningEffort::Low),
                Some(Effort::None)
                    if model.contains("astra") || model.starts_with("gpt-6.2-sol") =>
                {
                    anyhow::bail!("{model} requires at least low reasoning effort");
                }
                _ => {}
            }
        }
    }
    let native_max = model.starts_with("gpt-6") && effort == Some(Effort::Max);
    if !persistent && !native_max {
        return Ok(serde_json::to_vec(&request)?);
    }
    let mut body = serde_json::to_value(request)?;
    let object = body.as_object_mut().context("Expected request object")?;
    if persistent {
        object.insert(
            "context_management".to_string(),
            json!([{"type":"compaction","compact_threshold":threshold}]),
        );
        object.insert(
            "reasoning".to_string(),
            json!({"experimental":{"persistent":{"deadline":"24h"}}}),
        );
        let tools = object.entry("tools").or_insert(serde_json::Value::Null);
        if tools.is_null() {
            *tools = json!([]);
        }
        tools
            .as_array_mut()
            .context("Expected tools array")?
            .push(json!({"type":"clock"}));
        let input = object
            .get_mut("input")
            .and_then(serde_json::Value::as_array_mut)
            .context("Expected input array")?;
        let mut typed = std::mem::take(input).into_iter();
        let mut previous = 0;
        for (index, output) in replay.0 {
            input.extend(typed.by_ref().take(index - previous));
            input.extend(output);
            previous = index;
        }
        input.extend(typed);
    } else {
        let reasoning = object.entry("reasoning").or_insert(serde_json::Value::Null);
        if reasoning.is_null() {
            *reasoning = json!({});
        }
        reasoning
            .as_object_mut()
            .context("Expected reasoning object")?
            .insert("effort".to_string(), json!("max"));
    }
    Ok(serde_json::to_vec(&body)?)
}

#[cfg(test)]
mod tests {
    use async_openai::types::responses as oai;
    use forge_app::domain::{
        Context as ChatContext, ContextMessage, ModelId, ToolCallId, ToolChoice,
    };
    use forge_app::utils::enforce_strict_schema;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use crate::provider::FromDomain;
    use crate::provider::openai_responses::request::{
        codex_tool_parameters, has_open_additional_properties,
    };

    #[test]
    fn test_reasoning_config_conversion_with_effort() -> anyhow::Result<()> {
        use forge_domain::{Effort, ReasoningConfig};

        let fixture = ReasoningConfig {
            effort: Some(Effort::High),
            max_tokens: Some(2048),
            exclude: Some(false),
            enabled: None,
        };

        let actual = oai::Reasoning::from_domain(fixture)?;

        // Note: We can't easily assert the internal fields since ReasoningArgs
        // doesn't expose them after building. The fact that it builds without
        // error is the main verification.
        assert!(actual.effort.is_some());
        assert!(actual.summary.is_some());

        Ok(())
    }

    #[test]
    fn test_reasoning_config_conversion_with_enabled() -> anyhow::Result<()> {
        use forge_domain::ReasoningConfig;

        let fixture = ReasoningConfig {
            effort: None,
            max_tokens: None,
            exclude: None,
            enabled: Some(true),
        };

        let actual = oai::Reasoning::from_domain(fixture)?;

        // When enabled=true with no explicit effort, should default to Medium
        assert!(actual.effort.is_some());
        assert!(actual.summary.is_some());

        Ok(())
    }

    #[test]
    fn test_reasoning_config_conversion_with_exclude() -> anyhow::Result<()> {
        use forge_domain::{Effort, ReasoningConfig};

        let fixture = ReasoningConfig {
            effort: Some(Effort::Medium),
            max_tokens: None,
            exclude: Some(true),
            enabled: None,
        };

        let actual = oai::Reasoning::from_domain(fixture)?;

        // When exclude=true, should use Concise summary
        assert!(actual.effort.is_some());
        assert!(actual.summary.is_some());

        Ok(())
    }

    #[test]
    fn test_codex_request_with_reasoning_config() -> anyhow::Result<()> {
        use forge_domain::{Effort, ReasoningConfig};

        let reasoning = ReasoningConfig {
            effort: Some(Effort::High),
            max_tokens: Some(2048),
            exclude: Some(false),
            enabled: Some(true),
        };

        let context = ChatContext::default()
            .add_message(ContextMessage::user("Test", None))
            .reasoning(reasoning);

        let actual = oai::CreateResponse::from_domain(context)?;

        // Verify that reasoning config is set
        assert!(actual.reasoning.is_some());

        Ok(())
    }

    #[test]
    fn test_codex_request_with_reasoning_includes_encrypted_content() -> anyhow::Result<()> {
        use forge_domain::{Effort, ReasoningConfig};

        let reasoning = ReasoningConfig {
            effort: Some(Effort::High),
            max_tokens: None,
            exclude: None,
            enabled: Some(true),
        };

        let context = ChatContext::default()
            .add_message(ContextMessage::user("Test", None))
            .reasoning(reasoning);

        let actual = oai::CreateResponse::from_domain(context)?;

        let expected = Some(vec![oai::IncludeEnum::ReasoningEncryptedContent]);
        assert_eq!(actual.include, expected);

        Ok(())
    }

    #[test]
    fn test_codex_request_without_reasoning_has_no_include() -> anyhow::Result<()> {
        let context = ChatContext::default().add_message(ContextMessage::user("Test", None));

        let actual = oai::CreateResponse::from_domain(context)?;

        assert_eq!(actual.include, None);

        Ok(())
    }

    #[test]
    fn test_codex_request_from_context_converts_messages_tools_and_results() -> anyhow::Result<()> {
        let model = ModelId::from("codex-mini-latest");

        let tool_definition =
            forge_app::domain::ToolDefinition::new("shell").description("Run a shell command");

        let tool_call = forge_app::domain::ToolCallFull::new("shell")
            .call_id(ToolCallId::new("call_1"))
            .arguments(forge_app::domain::ToolCallArguments::from_json(
                r#"{"cmd":"echo hi"}"#,
            ));

        let tool_result = forge_app::domain::ToolResult::new("shell")
            .call_id(Some(ToolCallId::new("call_1")))
            .success("ok");

        let context = ChatContext::default()
            .add_message(ContextMessage::system("You are a helpful assistant."))
            .add_message(ContextMessage::user("Hello", None))
            .add_message(ContextMessage::assistant(
                "",
                None,
                None,
                Some(vec![tool_call]),
            ))
            .add_message(ContextMessage::tool_result(tool_result))
            .add_tool(tool_definition)
            .tool_choice(ToolChoice::Auto)
            .max_tokens(123usize);

        let mut actual = oai::CreateResponse::from_domain(context)?;
        actual.model = Some(model.as_str().to_string());

        assert_eq!(actual.model.as_deref(), Some("codex-mini-latest"));
        assert_eq!(
            actual.instructions.as_deref(),
            Some("You are a helpful assistant.")
        );
        assert_eq!(actual.max_output_tokens, Some(123));

        let oai::InputParam::Items(items) = actual.input else {
            anyhow::bail!("Expected items input");
        };

        // user + function_call + function_call_output
        assert_eq!(items.len(), 3);

        let oai::InputItem::EasyMessage(user_msg) = &items[0] else {
            anyhow::bail!("Expected first item to be a user message");
        };
        assert_eq!(user_msg.role, oai::Role::User);

        let oai::InputItem::Item(oai::Item::FunctionCall(call)) = &items[1] else {
            anyhow::bail!("Expected second item to be a function call");
        };
        assert_eq!(call.call_id, "call_1");
        assert_eq!(call.name, "shell");

        let oai::InputItem::Item(oai::Item::FunctionCallOutput(out)) = &items[2] else {
            anyhow::bail!("Expected third item to be a function call output");
        };
        assert_eq!(out.call_id, "call_1");

        Ok(())
    }

    // Common fixture functions
    fn fixture_tool_definition(name: &str) -> forge_app::domain::ToolDefinition {
        forge_app::domain::ToolDefinition::new(name).description("Test tool")
    }

    fn fixture_tool_call(name: &str, call_id: &str, args: &str) -> forge_app::domain::ToolCallFull {
        forge_app::domain::ToolCallFull::new(name)
            .call_id(ToolCallId::new(call_id))
            .arguments(forge_app::domain::ToolCallArguments::from_json(args))
    }

    #[test]
    fn test_codex_tool_parameters_removes_unsupported_uri_format() -> anyhow::Result<()> {
        let fixture = schemars::Schema::try_from(json!({
            "type": "object",
            "properties": {
                "url": {
                    "type": "string",
                    "format": "uri"
                }
            }
        }))
        .unwrap();

        let (actual, actual_strict) = codex_tool_parameters(&fixture)?;

        let expected = json!({
            "type": "object",
            "properties": {
                "url": {
                    "type": "string"
                }
            },
            "additionalProperties": false,
            "required": ["url"]
        });

        let expected_strict = true;
        assert_eq!(actual, expected);
        assert_eq!(actual_strict, expected_strict);

        Ok(())
    }

    #[test]
    fn test_has_open_additional_properties_detects_nested_true() {
        let fixture = json!({
            "type": "object",
            "properties": {
                "code": { "type": "string" },
                "data": {
                    "type": "object",
                    "additionalProperties": true
                }
            },
            "required": ["code", "data"],
            "additionalProperties": false
        });

        let actual = has_open_additional_properties(&fixture);

        let expected = true;
        assert_eq!(actual, expected);
    }

    #[test]
    fn test_codex_tool_parameters_disables_strict_for_nested_open_object() -> anyhow::Result<()> {
        let fixture = schemars::Schema::try_from(json!({
            "type": "object",
            "properties": {
                "code": { "type": "string" },
                "data": {
                    "type": "object",
                    "additionalProperties": true
                }
            },
            "required": ["code", "data"],
            "additionalProperties": false
        }))
        .unwrap();

        let (actual, actual_strict) = codex_tool_parameters(&fixture)?;

        let expected = json!({
            "type": "object",
            "properties": {
                "code": { "type": "string" },
                "data": {
                    "type": "object",
                    "additionalProperties": true
                }
            },
            "required": ["code", "data"],
            "additionalProperties": false
        });

        let expected_strict = false;
        assert_eq!(actual, expected);
        assert_eq!(actual_strict, expected_strict);

        Ok(())
    }

    #[test]
    fn test_codex_request_uses_non_strict_tool_for_nested_open_object() -> anyhow::Result<()> {
        let fixture_schema = schemars::Schema::try_from(json!({
            "type": "object",
            "properties": {
                "code": { "type": "string" },
                "data": {
                    "type": "object",
                    "additionalProperties": true
                }
            },
            "required": ["code", "data"],
            "additionalProperties": false
        }))
        .unwrap();
        let fixture_tool = forge_app::domain::ToolDefinition::new("mcp_jsmcp_tool_execute_code")
            .description("Execute code with structured data")
            .input_schema(fixture_schema);
        let fixture_context = ChatContext::default()
            .add_message(ContextMessage::user("Hello", None))
            .add_tool(fixture_tool)
            .tool_choice(ToolChoice::Auto);

        let actual = oai::CreateResponse::from_domain(fixture_context)?;

        let actual_tools = actual.tools.expect("Tools should be present");
        let oai::Tool::Function(actual_tool) = &actual_tools[0] else {
            anyhow::bail!("Expected function tool");
        };
        let expected = Some(false);
        assert_eq!(actual_tool.strict, expected);

        Ok(())
    }

    #[test]
    fn test_codex_tool_parameters_removes_mcp_schema_draft_marker() -> anyhow::Result<()> {
        let fixture = schemars::Schema::try_from(json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "additionalProperties": false,
            "type": "object",
            "properties": {
                "output_mode": {
                    "description": "Output mode",
                    "nullable": true,
                    "type": "string",
                    "enum": ["content", "files_with_matches", "count", null]
                }
            },
            "required": ["output_mode"]
        }))
        .unwrap();

        let (actual, actual_strict) = codex_tool_parameters(&fixture)?;

        let expected = json!({
            "additionalProperties": false,
            "type": "object",
            "properties": {
                "output_mode": {
                    "description": "Output mode",
                    "anyOf": [
                        {"type": "string", "enum": ["content", "files_with_matches", "count"]},
                        {"type": "null"}
                    ]
                }
            },
            "required": ["output_mode"]
        });
        let expected_strict = true;
        assert_eq!(actual, expected);
        assert_eq!(actual_strict, expected_strict);

        Ok(())
    }

    #[test]
    fn test_codex_tool_parameters_converts_datadog_metric_query_one_of() -> anyhow::Result<()> {
        let fixture = schemars::Schema::try_from(json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "additionalProperties": false,
            "type": "object",
            "properties": {
                "queries": {
                    "description": "Array of metric queries.",
                    "type": "array",
                    "items": {
                        "oneOf": [
                            {"type": "string"},
                            {
                                "type": "object",
                                "properties": {
                                    "metric_name": {"type": "string"},
                                    "space_aggregator": {
                                        "type": "string",
                                        "enum": ["avg", "sum", "min", "max"]
                                    }
                                }
                            }
                        ]
                    }
                }
            },
            "required": ["queries"]
        }))
        .unwrap();

        let (actual, actual_strict) = codex_tool_parameters(&fixture)?;

        let expected = json!({
            "additionalProperties": false,
            "type": "object",
            "properties": {
                "queries": {
                    "description": "Array of metric queries.",
                    "type": "array",
                    "items": {
                        "anyOf": [
                            {"type": "string"},
                            {
                                "type": "object",
                                "properties": {
                                    "metric_name": {"type": "string"},
                                    "space_aggregator": {
                                        "type": "string",
                                        "enum": ["avg", "sum", "min", "max"]
                                    }
                                },
                                "additionalProperties": false,
                                "required": ["metric_name", "space_aggregator"]
                            }
                        ]
                    }
                }
            },
            "required": ["queries"]
        });
        let expected_strict = true;
        assert_eq!(actual, expected);
        assert_eq!(actual_strict, expected_strict);

        Ok(())
    }

    #[test]
    fn test_codex_tool_parameters_sanitizes_unsupported_schema_keywords() -> anyhow::Result<()> {
        let fixture = schemars::Schema::try_from(json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "$id": "https://example.com/schema.json",
            "title": "Unsupported metadata",
            "type": "object",
            "properties": {
                "status": {
                    "const": "ok",
                    "default": "ok",
                    "description": "Status value"
                },
                "count": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 10,
                    "multipleOf": 1
                },
                "tags": {
                    "type": "array",
                    "prefixItems": [{"type": "string"}],
                    "minItems": 1,
                    "uniqueItems": true
                },
                "code": {
                    "type": "string",
                    "pattern": "^[A-Z]+$",
                    "minLength": 2,
                    "maxLength": 8
                }
            },
            "propertyNames": {"pattern": "^[a-z_]+$"},
            "patternProperties": {
                "^x-": {"type": "string"}
            },
            "required": ["status"],
            "additionalProperties": false
        }))
        .unwrap();

        let (actual, actual_strict) = codex_tool_parameters(&fixture)?;

        let expected = json!({
            "type": "object",
            "properties": {
                "status": {
                    "type": "string",
                    "enum": ["ok"],
                    "default": "ok",
                    "description": "Status value"
                },
                "count": {
                    "type": "integer",
                    "minimum": 1
                },
                "tags": {
                    "type": "array",
                    "items": {"type": "string"}
                },
                "code": {
                    "type": "string"
                }
            },
            "required": ["code", "count", "status", "tags"],
            "additionalProperties": false
        });
        let expected_strict = true;
        assert_eq!(actual, expected);
        assert_eq!(actual_strict, expected_strict);

        Ok(())
    }

    #[test]
    fn test_codex_request_tools_snapshot() -> anyhow::Result<()> {
        // Build a schema that exercises OpenAI strict-mode normalization:
        // - object schema receives additionalProperties=false
        // - required keys are sorted
        // - nullable + enum(null) is converted to anyOf
        let schema_value = serde_json::json!({
            "type": "object",
            "properties": {
                // Intentionally out-of-order to verify required keys are sorted.
                "zebra": {"type": "string"},
                "alpha": {"type": "string"},
                "output_mode": {
                    "description": "Output mode",
                    "nullable": true,
                    "type": "string",
                    "enum": ["content", "count", null]
                }
            }
        });
        let schema = schemars::Schema::try_from(schema_value).unwrap();

        let tool = forge_app::domain::ToolDefinition::new("shell")
            .description("Run a shell command")
            .input_schema(schema);

        let context = ChatContext::default()
            .add_message(ContextMessage::user("Hello", None))
            .add_tool(tool)
            .tool_choice(ToolChoice::Auto);

        let actual = oai::CreateResponse::from_domain(context)?;

        insta::assert_json_snapshot!("openai_responses_tools", actual.tools);

        Ok(())
    }

    #[test]
    fn test_codex_request_all_catalog_tools_snapshot() -> anyhow::Result<()> {
        use forge_app::domain::ToolCatalog;
        use strum::IntoEnumIterator;

        // Ensure we can serialize ALL built-in tool definitions into the OpenAI
        // Responses API tool format with strict JSON schema normalization.
        let tools = ToolCatalog::iter()
            .map(|tool| tool.definition())
            .collect::<Vec<_>>();

        let context = ChatContext::default()
            .add_message(ContextMessage::user("Hello", None))
            .tools(tools)
            .tool_choice(ToolChoice::Auto);

        let actual = oai::CreateResponse::from_domain(context)?;

        insta::assert_json_snapshot!("openai_responses_all_catalog_tools", actual.tools);

        Ok(())
    }

    #[test]
    fn test_tool_choice_none_conversion() -> anyhow::Result<()> {
        let actual = oai::ToolChoiceParam::from_domain(ToolChoice::None)?;
        assert!(matches!(
            actual,
            oai::ToolChoiceParam::Mode(oai::ToolChoiceOptions::None)
        ));
        Ok(())
    }

    #[test]
    fn test_tool_choice_auto_conversion() -> anyhow::Result<()> {
        let actual = oai::ToolChoiceParam::from_domain(ToolChoice::Auto)?;
        assert!(matches!(
            actual,
            oai::ToolChoiceParam::Mode(oai::ToolChoiceOptions::Auto)
        ));
        Ok(())
    }

    #[test]
    fn test_tool_choice_required_conversion() -> anyhow::Result<()> {
        let actual = oai::ToolChoiceParam::from_domain(ToolChoice::Required)?;
        assert!(matches!(
            actual,
            oai::ToolChoiceParam::Mode(oai::ToolChoiceOptions::Required)
        ));
        Ok(())
    }

    #[test]
    fn test_tool_choice_call_conversion() -> anyhow::Result<()> {
        let actual = oai::ToolChoiceParam::from_domain(ToolChoice::Call("test_tool".into()))?;
        assert!(matches!(
            actual,
            oai::ToolChoiceParam::Function(oai::ToolChoiceFunction { name, .. }) if name == "test_tool"
        ));
        Ok(())
    }

    #[test]
    fn test_reasoning_config_conversion_low_effort() -> anyhow::Result<()> {
        use forge_domain::{Effort, ReasoningConfig};

        let fixture = ReasoningConfig {
            effort: Some(Effort::Low),
            max_tokens: None,
            exclude: None,
            enabled: None,
        };

        let actual = oai::Reasoning::from_domain(fixture)?;
        assert!(actual.effort.is_some());
        assert!(actual.summary.is_some());

        Ok(())
    }

    #[test]
    fn test_reasoning_config_conversion_medium_effort() -> anyhow::Result<()> {
        use forge_domain::{Effort, ReasoningConfig};

        let fixture = ReasoningConfig {
            effort: Some(Effort::Medium),
            max_tokens: None,
            exclude: None,
            enabled: None,
        };

        let actual = oai::Reasoning::from_domain(fixture)?;
        assert!(actual.effort.is_some());
        assert!(actual.summary.is_some());

        Ok(())
    }

    #[test]
    fn test_reasoning_config_conversion_with_detailed_summary() -> anyhow::Result<()> {
        use forge_domain::{Effort, ReasoningConfig};

        let fixture = ReasoningConfig {
            effort: Some(Effort::Medium),
            max_tokens: None,
            exclude: Some(false),
            enabled: None,
        };

        let actual = oai::Reasoning::from_domain(fixture)?;
        assert!(actual.effort.is_some());
        assert!(actual.summary.is_some());

        Ok(())
    }

    #[test]
    fn test_reasoning_config_conversion_with_enabled_false() -> anyhow::Result<()> {
        use forge_domain::ReasoningConfig;

        let fixture = ReasoningConfig {
            effort: None,
            max_tokens: None,
            exclude: None,
            enabled: Some(false),
        };

        let actual = oai::Reasoning::from_domain(fixture)?;
        // When enabled=false, no effort should be set
        assert!(actual.effort.is_none());
        assert!(actual.summary.is_some());

        Ok(())
    }

    #[test]
    fn test_normalize_openai_json_schema_with_object_type() {
        let mut schema = serde_json::json!({
            "type": "object",
            "properties": {
                "name": {"type": "string"}
            }
        });

        enforce_strict_schema(&mut schema, true);

        assert_eq!(
            schema["additionalProperties"],
            serde_json::Value::Bool(false)
        );
        assert_eq!(schema["required"], serde_json::json!(["name"]));
    }

    #[test]
    fn test_normalize_openai_json_schema_with_properties_key() {
        let mut schema = serde_json::json!({
            "properties": {
                "age": {"type": "number"}
            }
        });

        enforce_strict_schema(&mut schema, true);

        assert_eq!(
            schema["additionalProperties"],
            serde_json::Value::Bool(false)
        );
        assert_eq!(schema["required"], serde_json::json!(["age"]));
    }

    #[test]
    fn test_normalize_openai_json_schema_without_properties() {
        let mut schema = serde_json::json!({
            "type": "object"
        });

        enforce_strict_schema(&mut schema, true);

        assert_eq!(
            schema["properties"],
            serde_json::Value::Object(serde_json::Map::new())
        );
        assert_eq!(
            schema["additionalProperties"],
            serde_json::Value::Bool(false)
        );
        assert_eq!(schema["required"], serde_json::json!([]));
    }

    #[test]
    fn test_normalize_openai_json_schema_with_nested_objects() {
        let mut schema = serde_json::json!({
            "type": "object",
            "properties": {
                "user": {
                    "type": "object",
                    "properties": {
                        "name": {"type": "string"}
                    }
                }
            }
        });

        enforce_strict_schema(&mut schema, true);

        // Top level should have additionalProperties
        assert_eq!(
            schema["additionalProperties"],
            serde_json::Value::Bool(false)
        );
        assert_eq!(schema["required"], serde_json::json!(["user"]));

        // Nested object should also be normalized
        assert_eq!(
            schema["properties"]["user"]["additionalProperties"],
            serde_json::Value::Bool(false)
        );
        assert_eq!(
            schema["properties"]["user"]["required"],
            serde_json::json!(["name"])
        );
    }

    #[test]
    fn test_normalize_openai_json_schema_with_array() {
        let mut schema = serde_json::json!({
            "type": "array",
            "items": {
                "type": "object",
                "properties": {
                    "id": {"type": "string"}
                }
            }
        });

        enforce_strict_schema(&mut schema, true);

        // Array items should be normalized
        assert_eq!(
            schema["items"]["additionalProperties"],
            serde_json::Value::Bool(false)
        );
        assert_eq!(schema["items"]["required"], serde_json::json!(["id"]));
    }

    #[test]
    fn test_normalize_openai_json_schema_with_string() {
        let mut schema = serde_json::json!({
            "type": "string"
        });

        enforce_strict_schema(&mut schema, true);

        // Should not modify non-object types
        assert_eq!(schema, serde_json::json!({"type": "string"}));
    }

    #[test]
    fn test_normalize_openai_json_schema_sorts_required_keys() {
        let mut schema = serde_json::json!({
            "type": "object",
            "properties": {
                "zebra": {"type": "string"},
                "alpha": {"type": "string"},
                "beta": {"type": "string"}
            }
        });

        enforce_strict_schema(&mut schema, true);

        assert_eq!(
            schema["required"],
            serde_json::json!(["alpha", "beta", "zebra"])
        );
    }
    #[test]
    fn test_codex_request_sets_prompt_cache_key_from_conversation_id() -> anyhow::Result<()> {
        use forge_domain::ConversationId;

        let conversation_id = ConversationId::generate();
        let context = ChatContext::default()
            .conversation_id(conversation_id)
            .add_message(ContextMessage::user("Hello", None));

        let actual = oai::CreateResponse::from_domain(context)?;
        let expected = Some(conversation_id.to_string());

        assert_eq!(actual.prompt_cache_key, expected);

        Ok(())
    }

    #[test]
    fn test_codex_request_without_conversation_id_has_no_prompt_cache_key() -> anyhow::Result<()> {
        let context = ChatContext::default().add_message(ContextMessage::user("Hello", None));

        let actual = oai::CreateResponse::from_domain(context)?;

        assert_eq!(actual.prompt_cache_key, None);

        Ok(())
    }

    #[test]
    fn test_codex_request_maps_reasoning_encrypted_and_summary_to_reasoning_input_items()
    -> anyhow::Result<()> {
        use forge_domain::ReasoningFull;

        let context = ChatContext::default()
            .add_message(ContextMessage::assistant(
                "",
                None,
                Some(vec![
                    ReasoningFull::default()
                        .type_of(Some("reasoning.encrypted".to_string()))
                        .id(Some("rs_123".to_string()))
                        .data(Some("enc_payload_1".to_string())),
                    ReasoningFull::default()
                        .type_of(Some("reasoning.summary".to_string()))
                        .id(Some("rs_123".to_string()))
                        .text(Some("Summary of reasoning".to_string())),
                    ReasoningFull::default()
                        .type_of(Some("reasoning.text".to_string()))
                        .id(Some("rs_123".to_string()))
                        .text(Some(
                            "visible reasoning should not be in summary".to_string(),
                        )),
                ]),
                None,
            ))
            .add_message(ContextMessage::user("continue", None));

        let actual = oai::CreateResponse::from_domain(context)?;

        let oai::InputParam::Items(items) = actual.input else {
            anyhow::bail!("Expected items input");
        };

        assert_eq!(items.len(), 2);
        assert!(matches!(
            &items[0],
            oai::InputItem::Item(oai::Item::Reasoning(_))
        ));
        assert!(matches!(&items[1], oai::InputItem::EasyMessage(_)));

        let oai::InputItem::Item(oai::Item::Reasoning(reasoning_item)) = &items[0] else {
            anyhow::bail!("Expected first item to be reasoning item");
        };

        let expected = oai::ReasoningItem {
            id: Some("rs_123".to_string()),
            summary: vec![oai::SummaryPart::SummaryText(oai::SummaryTextContent {
                text: "Summary of reasoning".to_string(),
            })],
            content: None,
            encrypted_content: Some("enc_payload_1".to_string()),
            status: None,
        };

        assert_eq!(reasoning_item, &expected);

        Ok(())
    }

    #[tokio::test]
    async fn test_replays_encrypted_reasoning_after_reopening_conversation_database() {
        use std::sync::Arc;

        use forge_domain::{
            Conversation, ConversationRepository, MessagePhase, ReasoningFull, TextMessage,
            ToolResult, WorkspaceHash,
        };

        use crate::conversation::ConversationRepositoryImpl;
        use crate::database::{DatabasePool, PoolConfig};

        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("forge.db");
        let open_repository = || {
            let pool = DatabasePool::try_from(PoolConfig::new(database.clone())).unwrap();
            ConversationRepositoryImpl::new(Arc::new(pool), WorkspaceHash::new(0))
        };

        let mut assistant = TextMessage::assistant(
            "Checking the project",
            Some(vec![
                ReasoningFull::default()
                    .type_of(Some("reasoning.encrypted".to_string()))
                    .id(Some("rs_restart".to_string()))
                    .data(Some("opaque_test_payload".to_string())),
                ReasoningFull::default()
                    .type_of(Some("reasoning.summary".to_string()))
                    .id(Some("rs_restart".to_string()))
                    .text(Some("First turn summary".to_string())),
            ]),
            None,
        );
        assistant.phase = Some(MessagePhase::Commentary);
        assistant.tool_calls = Some(vec![fixture_tool_call(
            "read",
            "call_restart",
            r#"{"path":"README.md"}"#,
        )]);
        let tool_result = ToolResult::new("read")
            .call_id(Some(ToolCallId::new("call_restart")))
            .success("Project README");
        let fixture = Conversation::generate().context(
            ChatContext::default()
                .add_message(ContextMessage::user("Start", None))
                .add_message(ContextMessage::Text(assistant))
                .add_message(ContextMessage::tool_result(tool_result)),
        );
        let conversation_id = fixture.id;
        {
            let repository = open_repository();
            repository.upsert_conversation(fixture).await.unwrap();
        }

        let repository = open_repository();
        let resumed = repository
            .get_conversation(&conversation_id)
            .await
            .unwrap()
            .unwrap();
        let request = oai::CreateResponse::from_domain(
            resumed
                .context
                .unwrap()
                .add_message(ContextMessage::user("Continue", None)),
        )
        .unwrap();
        let items = serde_json::to_value(request.input).unwrap();
        let actual = items
            .as_array()
            .unwrap()
            .iter()
            .map(|item| match item["type"].as_str().unwrap() {
                "reasoning" => json!([
                    item["type"],
                    item["id"],
                    item["encrypted_content"],
                    item["summary"]
                ]),
                "message" => json!([item["role"], item["phase"]]),
                _ => json!([item["type"], item["call_id"]]),
            })
            .collect::<Vec<_>>();

        let expected = json!([
            ["user", null],
            ["reasoning", "rs_restart", "opaque_test_payload", [{"type":"summary_text","text":"First turn summary"}]],
            ["assistant", "commentary"],
            ["function_call", "call_restart"],
            ["function_call_output", "call_restart"],
            ["user", null]
        ]);
        assert_eq!(serde_json::Value::Array(actual), expected);
    }

    #[test]
    fn test_codex_request_skips_invalid_encrypted_reasoning_details() -> anyhow::Result<()> {
        use forge_domain::ReasoningFull;

        let context = ChatContext::default()
            .add_message(ContextMessage::assistant(
                "",
                None,
                Some(vec![
                    ReasoningFull::default()
                        .type_of(Some("reasoning.encrypted".to_string()))
                        .id(Some("".to_string()))
                        .data(Some("enc_missing_id".to_string())),
                    ReasoningFull::default()
                        .type_of(Some("reasoning.encrypted".to_string()))
                        .id(Some("rs_missing_data".to_string())),
                    ReasoningFull::default()
                        .type_of(Some("reasoning.encrypted".to_string()))
                        .id(Some("rs_ok".to_string()))
                        .data(Some("enc_ok".to_string())),
                ]),
                None,
            ))
            .add_message(ContextMessage::user("continue", None));

        let actual = oai::CreateResponse::from_domain(context)?;

        let oai::InputParam::Items(items) = actual.input else {
            anyhow::bail!("Expected items input");
        };

        assert_eq!(items.len(), 2);
        assert!(matches!(
            &items[0],
            oai::InputItem::Item(oai::Item::Reasoning(_))
        ));

        let oai::InputItem::Item(oai::Item::Reasoning(reasoning_item)) = &items[0] else {
            anyhow::bail!("Expected first item to be reasoning item");
        };

        let expected = oai::ReasoningItem {
            id: Some("rs_ok".to_string()),
            summary: vec![],
            content: None,
            encrypted_content: Some("enc_ok".to_string()),
            status: None,
        };

        assert_eq!(reasoning_item, &expected);

        Ok(())
    }

    #[test]
    fn test_codex_request_with_temperature() -> anyhow::Result<()> {
        use forge_app::domain::Temperature;

        let context = ChatContext::default()
            .add_message(ContextMessage::user("Hello", None))
            .temperature(Temperature::from(0.7));

        let actual = oai::CreateResponse::from_domain(context)?;

        assert_eq!(actual.temperature, Some(0.7));

        Ok(())
    }

    #[test]
    fn test_codex_request_with_empty_assistant_message() -> anyhow::Result<()> {
        let tool_call = fixture_tool_call("shell", "call_1", r#"{"cmd":"ls"}"#);

        let context = ChatContext::default()
            .add_message(ContextMessage::user("Run command", None))
            .add_message(ContextMessage::assistant(
                "",
                None,
                None,
                Some(vec![tool_call]),
            ))
            .add_message(ContextMessage::tool_result(
                forge_app::domain::ToolResult::new("shell")
                    .call_id(Some(ToolCallId::new("call_1")))
                    .success("output"),
            ));

        let actual = oai::CreateResponse::from_domain(context)?;

        let oai::InputParam::Items(items) = actual.input else {
            anyhow::bail!("Expected items input");
        };

        // Should only have user message, function call, and function call
        // output Empty assistant message should be skipped
        assert_eq!(items.len(), 3);

        Ok(())
    }

    #[test]
    fn test_codex_request_with_multiple_tool_calls() -> anyhow::Result<()> {
        let tool_call1 = fixture_tool_call("shell", "call_1", r#"{"cmd":"ls"}"#);
        let tool_call2 = fixture_tool_call("search", "call_2", r#"{"query":"test"}"#);

        let context = ChatContext::default()
            .add_message(ContextMessage::user("Do two things", None))
            .add_message(ContextMessage::assistant(
                "",
                None,
                None,
                Some(vec![tool_call1, tool_call2]),
            ));

        let actual = oai::CreateResponse::from_domain(context)?;

        let oai::InputParam::Items(items) = actual.input else {
            anyhow::bail!("Expected items input");
        };

        // Should have user message and 2 function calls
        assert_eq!(items.len(), 3);

        Ok(())
    }

    #[test]
    fn test_codex_request_with_multiple_system_messages() -> anyhow::Result<()> {
        let context = ChatContext::default()
            .add_message(ContextMessage::system("System 1"))
            .add_message(ContextMessage::system("System 2"))
            .add_message(ContextMessage::user("Hello", None));

        let actual = oai::CreateResponse::from_domain(context)?;

        assert_eq!(actual.instructions.as_deref(), Some("System 1"));

        let oai::InputParam::Items(items) = actual.input else {
            anyhow::bail!("Expected items input");
        };

        // System 2 (Developer) + User
        assert_eq!(items.len(), 2);

        let oai::InputItem::EasyMessage(dev_msg) = &items[0] else {
            anyhow::bail!("Expected first item to be a message");
        };
        assert_eq!(dev_msg.role, oai::Role::Developer);
        assert_eq!(
            dev_msg.content,
            oai::EasyInputContent::Text("System 2".to_string())
        );

        Ok(())
    }

    #[test]
    fn test_codex_request_with_tool_choice_required() -> anyhow::Result<()> {
        let tool = fixture_tool_definition("shell");

        let context = ChatContext::default()
            .add_message(ContextMessage::user("Hello", None))
            .add_tool(tool)
            .tool_choice(ToolChoice::Required);

        let actual = oai::CreateResponse::from_domain(context)?;

        assert!(matches!(
            actual.tool_choice,
            Some(oai::ToolChoiceParam::Mode(oai::ToolChoiceOptions::Required))
        ));

        Ok(())
    }

    #[test]
    fn test_codex_request_with_tool_choice_function() -> anyhow::Result<()> {
        let tool = fixture_tool_definition("shell");

        let context = ChatContext::default()
            .add_message(ContextMessage::user("Hello", None))
            .add_tool(tool)
            .tool_choice(ToolChoice::Call("shell".into()));

        let actual = oai::CreateResponse::from_domain(context)?;

        assert!(matches!(
            actual.tool_choice,
            Some(oai::ToolChoiceParam::Function(oai::ToolChoiceFunction { name, .. })) if name == "shell"
        ));

        Ok(())
    }

    #[test]
    fn test_codex_request_without_tools() -> anyhow::Result<()> {
        let context = ChatContext::default().add_message(ContextMessage::user("Hello", None));

        let actual = oai::CreateResponse::from_domain(context)?;

        assert!(actual.tools.is_none());
        assert!(actual.tool_choice.is_none());

        Ok(())
    }

    #[test]
    fn test_codex_request_with_image_input_is_supported() -> anyhow::Result<()> {
        use forge_domain::Image;

        let image = Image::new_base64("test123".to_string(), "image/png");
        let context = ChatContext::default().add_message(ContextMessage::Image(image));

        let actual = oai::CreateResponse::from_domain(context)?;

        let oai::InputParam::Items(items) = actual.input else {
            anyhow::bail!("Expected items input");
        };

        assert_eq!(items.len(), 1);

        let oai::InputItem::EasyMessage(message) = &items[0] else {
            anyhow::bail!("Expected first item to be an EasyMessage");
        };

        assert_eq!(message.role, oai::Role::User);

        let oai::EasyInputContent::ContentList(content) = &message.content else {
            anyhow::bail!("Expected ContentList for image message content");
        };

        assert_eq!(content.len(), 1);

        let oai::InputContent::InputImage(image) = &content[0] else {
            anyhow::bail!("Expected InputImage content");
        };

        assert_eq!(image.detail, oai::ImageDetail::Auto);
        assert!(image.file_id.is_none());
        assert_eq!(
            image.image_url.as_deref(),
            Some("data:image/png;base64,test123")
        );

        Ok(())
    }

    #[test]
    fn test_codex_request_with_tool_call_missing_call_id_returns_error() {
        let tool_call = forge_app::domain::ToolCallFull::new("shell").arguments(
            forge_app::domain::ToolCallArguments::from_json(r#"{"cmd":"ls"}"#),
        );

        let context = ChatContext::default()
            .add_message(ContextMessage::user("Run command", None))
            .add_message(ContextMessage::assistant(
                "",
                None,
                None,
                Some(vec![tool_call]),
            ));

        let result = oai::CreateResponse::from_domain(context);

        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("Tool call is missing call_id")
        );
    }

    #[test]
    fn test_codex_request_with_tool_result_missing_call_id_returns_error() {
        let context = ChatContext::default()
            .add_message(ContextMessage::user("Run command", None))
            .add_message(ContextMessage::tool_result(
                forge_app::domain::ToolResult::new("shell").success("output"),
            ));

        let result = oai::CreateResponse::from_domain(context);

        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("Tool result is missing call_id")
        );
    }

    #[test]
    fn test_codex_request_with_max_tokens_overflow_returns_error() {
        let context = ChatContext::default()
            .add_message(ContextMessage::user("Hello", None))
            .max_tokens(u32::MAX as usize + 1);

        let result = oai::CreateResponse::from_domain(context);

        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("max_tokens must fit into u32")
        );
    }

    #[test]
    fn test_codex_request_preserves_phase_on_assistant_message() -> anyhow::Result<()> {
        use forge_app::domain::{MessagePhase, TextMessage};
        use forge_domain::Role;

        let mut assistant_msg = TextMessage::new(Role::Assistant, "Thinking about this...");
        assistant_msg.phase = Some(MessagePhase::Commentary);

        let context = ChatContext::default()
            .add_message(ContextMessage::user("Hello", None))
            .add_entry(forge_app::domain::MessageEntry::from(ContextMessage::Text(
                assistant_msg,
            )))
            .add_message(ContextMessage::user("Continue", None));

        let actual = oai::CreateResponse::from_domain(context)?;

        let oai::InputParam::Items(items) = actual.input else {
            anyhow::bail!("Expected items input");
        };

        // Find the assistant EasyMessage
        let assistant_item = items
            .iter()
            .find(|item| {
                matches!(
                    item,
                    oai::InputItem::EasyMessage(msg) if msg.role == oai::Role::Assistant
                )
            })
            .expect("Should have an assistant message");

        let oai::InputItem::EasyMessage(msg) = assistant_item else {
            anyhow::bail!("Expected EasyMessage");
        };

        assert_eq!(msg.phase, Some(oai::MessagePhase::Commentary));

        Ok(())
    }

    #[test]
    fn test_codex_request_preserves_final_answer_phase() -> anyhow::Result<()> {
        use forge_app::domain::{MessagePhase, TextMessage};
        use forge_domain::Role;

        let mut assistant_msg = TextMessage::new(Role::Assistant, "The answer is 42.");
        assistant_msg.phase = Some(MessagePhase::FinalAnswer);

        let context = ChatContext::default()
            .add_message(ContextMessage::user("What is the answer?", None))
            .add_entry(forge_app::domain::MessageEntry::from(ContextMessage::Text(
                assistant_msg,
            )))
            .add_message(ContextMessage::user("Thanks", None));

        let actual = oai::CreateResponse::from_domain(context)?;

        let oai::InputParam::Items(items) = actual.input else {
            anyhow::bail!("Expected items input");
        };

        let assistant_item = items
            .iter()
            .find(|item| {
                matches!(
                    item,
                    oai::InputItem::EasyMessage(msg) if msg.role == oai::Role::Assistant
                )
            })
            .expect("Should have an assistant message");

        let oai::InputItem::EasyMessage(msg) = assistant_item else {
            anyhow::bail!("Expected EasyMessage");
        };

        assert_eq!(msg.phase, Some(oai::MessagePhase::FinalAnswer));

        Ok(())
    }

    #[test]
    fn test_codex_request_no_phase_when_none() -> anyhow::Result<()> {
        let context = ChatContext::default()
            .add_message(ContextMessage::user("Hello", None))
            .add_message(ContextMessage::assistant("Response", None, None, None))
            .add_message(ContextMessage::user("Continue", None));

        let actual = oai::CreateResponse::from_domain(context)?;

        let oai::InputParam::Items(items) = actual.input else {
            anyhow::bail!("Expected items input");
        };

        let assistant_item = items
            .iter()
            .find(|item| {
                matches!(
                    item,
                    oai::InputItem::EasyMessage(msg) if msg.role == oai::Role::Assistant
                )
            })
            .expect("Should have an assistant message");

        let oai::InputItem::EasyMessage(msg) = assistant_item else {
            anyhow::bail!("Expected EasyMessage");
        };

        assert_eq!(msg.phase, None);

        Ok(())
    }

    #[test]
    fn openai_structured_output_normalizes_schema() {
        let schema = schemars::Schema::try_from(json!({
            "title": "title", "type": "object", "properties": {"title":{"type":"string"}}
        }))
        .unwrap();
        let fixture = ChatContext::default()
            .response_format(forge_domain::ResponseFormat::JsonSchema(Box::new(schema)));
        let bytes = super::openai_body("gpt-6.3-astra", fixture).unwrap();
        let actual: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let format = &actual["text"]["format"];
        assert_eq!(format["type"], "json_schema");
        assert_eq!(format["name"], "title");
        assert_eq!(format["strict"], true);
        assert_eq!(format["schema"]["required"], json!(["title"]));
        assert_eq!(format["schema"]["additionalProperties"], false);
        assert!(actual.get("tools").is_none());
        assert!(actual.get("context_management").is_none());
    }

    #[test]
    fn persistent_request_replays_from_last_checkpoint_in_order() {
        use forge_domain::{Effort, ReasoningConfig, ReasoningFull};
        let output = json!([
            {"type":"compaction","encrypted_content":"old"},
            {"type":"compaction","encrypted_content":"latest"},
            {"type":"configuration_update","id":"cfg"},
            {"type":"reasoning_deadline","deadline":"unchanged","reason":"activated"},
            {"type":"function_call","name":"read","arguments":"{}","call_id":"call_1"}
        ]);
        let fixture = ChatContext::default()
            .compact_threshold(42000_usize)
            .reasoning(ReasoningConfig::default().effort(Effort::Persistent))
            .add_message(ContextMessage::system("Keep instructions"))
            .add_message(ContextMessage::user("Already compacted", None))
            .add_message(ContextMessage::assistant(
                "",
                None,
                Some(vec![ReasoningFull {
                    type_of: Some(ReasoningFull::OPENAI_OUTPUT.into()),
                    data: Some(output.to_string()),
                    ..Default::default()
                }]),
                Some(vec![fixture_tool_call("read", "call_1", "{}")]),
            ))
            .add_message(ContextMessage::tool_result(
                forge_domain::ToolResult::new("read")
                    .call_id(Some(ToolCallId::new("call_1")))
                    .success("ok"),
            ));
        let bytes = super::openai_body("gpt-6.3-astra", fixture).unwrap();
        let actual: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            actual["context_management"],
            json!([{"type":"compaction","compact_threshold":42000}])
        );
        assert_eq!(actual["instructions"], "Keep instructions");
        let input = actual["input"].as_array().unwrap();
        assert_eq!(input.len(), 5);
        assert_eq!(&input[..4], &output.as_array().unwrap()[1..]);
        assert_eq!(input[4]["type"], "function_call_output");
        assert_eq!(input[4]["call_id"], "call_1");
    }

    #[test]
    fn persistent_compaction_respects_api_minimum() {
        use forge_domain::{Effort, ReasoningConfig};
        let fixture = ChatContext::default()
            .compact_threshold(50_usize)
            .reasoning(ReasoningConfig::default().effort(Effort::Persistent));
        let bytes = super::openai_body("gpt-6.3-astra", fixture).unwrap();
        let actual: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(actual["context_management"][0]["compact_threshold"], 1000);
    }

    #[test]
    fn persistent_mode_is_scoped_to_astra() {
        use forge_domain::{Effort, ReasoningConfig};
        let fixture =
            ChatContext::default().reasoning(ReasoningConfig::default().effort(Effort::Persistent));
        let actual = super::openai_body("gpt-6.2-sol", fixture);
        assert!(actual.is_err());
    }

    #[test]
    fn native_max_and_legacy_fallback() {
        use forge_domain::{Effort, ReasoningConfig};
        let fixture =
            ChatContext::default().reasoning(ReasoningConfig::default().effort(Effort::Max));
        let actual = ["gpt-6.3-astra", "gpt-5.2"].map(|model| {
            let bytes = super::openai_body(model, fixture.clone()).unwrap();
            let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            body["reasoning"]["effort"].clone()
        });
        assert_eq!(actual, [json!("max"), json!("xhigh")]);
    }
}

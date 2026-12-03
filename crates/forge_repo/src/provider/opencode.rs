use std::sync::Arc;

use anyhow::Result;
use forge_app::domain::{
    ChatCompletionMessage, Context as ChatContext, Model, ModelId, Provider, ProviderResponse,
    ResultStream,
};
use forge_app::{EnvironmentInfra, HttpInfra};
use forge_domain::{ChatRepository, ModelApi};
use url::Url;

use crate::provider::anthropic::AnthropicResponseRepository;
use crate::provider::google::GoogleResponseRepository;
use crate::provider::openai::OpenAIResponseRepository;
use crate::provider::openai_responses::OpenAIResponsesResponseRepository;

/// Routes OpenCode Models and Go through their supported inference APIs.
pub struct OpenCodeZenResponseRepository<F> {
    openai_repo: OpenAIResponseRepository<F>,
    codex_repo: OpenAIResponsesResponseRepository<F>,
    anthropic_repo: AnthropicResponseRepository<F>,
    google_repo: GoogleResponseRepository<F>,
}

impl<F: HttpInfra + EnvironmentInfra<Config = forge_config::ForgeConfig> + Sync>
    OpenCodeZenResponseRepository<F>
{
    pub fn new(infra: Arc<F>) -> Self {
        Self {
            openai_repo: OpenAIResponseRepository::new(infra.clone()),
            codex_repo: OpenAIResponsesResponseRepository::new(infra.clone()),
            anthropic_repo: AnthropicResponseRepository::new(infra.clone()),
            google_repo: GoogleResponseRepository::new(infra.clone()),
        }
    }

    pub async fn chat(
        &self,
        model_id: &ModelId,
        context: ChatContext,
        mut provider: Provider<Url>,
    ) -> ResultStream<ChatCompletionMessage, anyhow::Error> {
        let (backend, url) = model_endpoint(&provider, model_id)?;
        provider.url = url;
        provider.response = Some(backend.clone());

        match backend {
            ProviderResponse::Anthropic => {
                self.anthropic_repo.chat(model_id, context, provider).await
            }
            ProviderResponse::OpenAIResponses => {
                self.codex_repo.chat(model_id, context, provider).await
            }
            ProviderResponse::Google => self.google_repo.chat(model_id, context, provider).await,
            ProviderResponse::OpenAI => self.openai_repo.chat(model_id, context, provider).await,
            _ => anyhow::bail!("Unsupported OpenCode backend: {backend:?}"),
        }
    }

    pub async fn models(&self, provider: Provider<Url>) -> Result<Vec<Model>> {
        // For OpenCode Zen, we use hardcoded models from the provider config
        // The models are already loaded from provider.json
        if let Some(models) = provider.models() {
            match models {
                forge_domain::ModelSource::Hardcoded(models) => Ok(models.clone()),
                forge_domain::ModelSource::Url(_) => {
                    // Should not happen for OpenCode Zen as we hardcode models
                    Ok(vec![])
                }
            }
        } else {
            Ok(vec![])
        }
    }
}

/// Resolves the wire format and URL as a pair. Some models use different
/// formats on Go and Zen, so the provider's catalog takes precedence.
fn model_endpoint(provider: &Provider<Url>, model_id: &ModelId) -> Result<(ProviderResponse, Url)> {
    let api = provider.model_api(model_id).unwrap_or_else(|| {
        // Preserve routing for older catalogs and manually entered model IDs.
        let id = model_id.as_str();
        if id.starts_with("claude-") {
            ModelApi::Messages
        } else if id.starts_with("gpt-5") || id.starts_with("gpt-6") {
            ModelApi::Responses
        } else if id.starts_with("gemini-") {
            ModelApi::GenerateContent
        } else {
            ModelApi::ChatCompletions
        }
    });
    let (backend, current, legacy) = match api {
        ModelApi::Messages => (
            ProviderResponse::Anthropic,
            "anthropic/v1/messages",
            "v1/messages",
        ),
        ModelApi::Responses => (
            ProviderResponse::OpenAIResponses,
            "openai/v1/responses",
            "v1/responses",
        ),
        ModelApi::GenerateContent => (ProviderResponse::Google, "google/v1beta", "v1"),
        ModelApi::ChatCompletions => (
            ProviderResponse::OpenAI,
            "openai/v1/chat/completions",
            "v1/chat/completions",
        ),
        ModelApi::ResponsesLite => anyhow::bail!("OpenCode does not serve Codex Responses Lite"),
    };
    let mut url = provider.url.clone();
    let base = url.path().trim_end_matches('/');
    let suffix = if base.ends_with("/inference") || base.ends_with("/inference/go") {
        current
    } else {
        legacy
    };
    url.set_path(&format!("{base}/{suffix}"));
    Ok((backend, url))
}

#[cfg(test)]
mod tests {
    use forge_domain::{ModelSource, ProviderId, ProviderType};
    use pretty_assertions::assert_eq;

    use super::*;

    fn fixture(base: &str, models: Vec<Model>) -> Provider<Url> {
        Provider {
            id: ProviderId::OPENCODE_GO,
            provider_type: ProviderType::Llm,
            url: Url::parse(base).unwrap(),
            response: Some(ProviderResponse::OpenCode),
            models: Some(ModelSource::Hardcoded(models)),
            auth_methods: vec![],
            url_params: vec![],
            custom_headers: None,
            credential: None,
        }
    }

    #[test]
    fn model_uses_its_providers_protocol_and_prefix() {
        let model_id = ModelId::from("qwen3.8-max");
        for (base, api, backend, path) in [
            (
                "https://opencode.ai/inference",
                ModelApi::ChatCompletions,
                ProviderResponse::OpenAI,
                "/inference/openai/v1/chat/completions",
            ),
            (
                "https://opencode.ai/inference/go",
                ModelApi::Messages,
                ProviderResponse::Anthropic,
                "/inference/go/anthropic/v1/messages",
            ),
        ] {
            let provider = fixture(base, vec![Model::new(model_id.clone()).model_api(api)]);
            let (actual_backend, url) = model_endpoint(&provider, &model_id).unwrap();
            assert_eq!((actual_backend, url.path()), (backend, path));
        }
    }

    #[test]
    fn legacy_catalog_and_custom_base_keep_family_routing() {
        let provider = fixture("https://proxy.example/custom/go", vec![]);
        for (id, backend, path) in [
            (
                "claude-opus-5",
                ProviderResponse::Anthropic,
                "/custom/go/v1/messages",
            ),
            (
                "gpt-5.4",
                ProviderResponse::OpenAIResponses,
                "/custom/go/v1/responses",
            ),
            (
                "gpt-6.2-sol",
                ProviderResponse::OpenAIResponses,
                "/custom/go/v1/responses",
            ),
            ("gemini-4-neon", ProviderResponse::Google, "/custom/go/v1"),
            (
                "glm-5.4",
                ProviderResponse::OpenAI,
                "/custom/go/v1/chat/completions",
            ),
        ] {
            let (actual_backend, url) = model_endpoint(&provider, &id.into()).unwrap();
            assert_eq!((actual_backend, url.path()), (backend, path));
        }
    }
}

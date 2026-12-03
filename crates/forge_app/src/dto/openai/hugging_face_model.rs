use forge_domain::Model;
use serde::Deserialize;

#[derive(Deserialize)]
struct Route {
    status: String,
    context_length: Option<u64>,
    supports_tools: Option<bool>,
    supported_parameters: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct RoutedModel {
    #[serde(flatten)]
    model: super::Model,
    providers: Option<Vec<Route>>,
}

impl RoutedModel {
    fn into_available_model(self) -> Option<Model> {
        let mut model: Model = self.model.into();
        let Some(routes) = self.providers else {
            return Some(model);
        };
        let mut live = routes
            .iter()
            .filter(|route| route.status == "live")
            .peekable();
        live.peek()?;
        // The router can select among several live endpoints. Use the smallest
        // reported window; tool requests can use any route that serves tools.
        model.context_length = live.clone().filter_map(|route| route.context_length).min();
        model.tools_supported = live.clone().filter_map(|route| route.supports_tools).max();
        let supports_parameter = |name: &str| {
            live.clone()
                .filter_map(|route| route.supported_parameters.as_ref())
                .map(|params| params.iter().any(|param| param == name))
                .max()
        };
        model.supports_reasoning = supports_parameter("reasoning");
        model.supports_parallel_tool_calls = supports_parameter("parallel_tool_calls");
        Some(model)
    }
}

/// Reads the live routes and their model capabilities from Hugging Face's
/// catalog.
///
/// # Errors
/// Returns a JSON error if the response is not a model list.
pub fn hugging_face_models(body: &str) -> serde_json::Result<Vec<Model>> {
    #[derive(Deserialize)]
    struct ModelList {
        data: Vec<RoutedModel>,
    }

    let list: ModelList = serde_json::from_str(body)?;
    Ok(list
        .data
        .into_iter()
        .filter_map(RoutedModel::into_available_model)
        .collect())
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn only_live_routes_contribute_to_chat_capabilities() {
        let fixture = serde_json::json!({"data": [
            {"id": "org/chat", "providers": [
                {"status": "live", "context_length": 100_000, "supports_tools": true,
                 "supported_parameters": ["tools", "reasoning"]},
                {"status": "live", "context_length": 64_000, "supports_tools": false},
                {"status": "offline", "context_length": 4096, "supported_parameters": ["parallel_tool_calls"]}
            ]},
            {"id": "org/offline", "providers": []}
        ]});

        let actual = hugging_face_models(&fixture.to_string()).unwrap();
        let expected = vec![
            Model::new("org/chat")
                .context_length(64_000)
                .tools_supported(true)
                .supports_reasoning(true)
                .supports_parallel_tool_calls(false),
        ];
        assert_eq!(actual, expected);
    }
}

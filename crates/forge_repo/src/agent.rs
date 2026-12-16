use std::sync::Arc;

use anyhow::{Context, Result};
use forge_app::{AgentRepository, DirectoryReaderInfra, EnvironmentInfra, FileInfoInfra};
use forge_config::ForgeConfig;
use forge_domain::{ModelId, ProviderId, Template, ToolName};
use gray_matter::Matter;
use gray_matter::engine::YAML;

use crate::agent_definition::AgentDefinition;

/// Agents embedded in the binary, as `(name, definition)` pairs.
const BUILT_IN_AGENTS: [(&str, &str); 4] = [
    ("forge", include_str!("agents/forge.md")),
    ("helios", include_str!("agents/helios.md")),
    ("muse", include_str!("agents/muse.md")),
    ("sage", include_str!("agents/sage.md")),
];

/// Agents whose `task` tool follows the `subagents` config flag.
const SUBAGENT_AWARE_AGENTS: [&str; 2] = ["forge", "helios"];

/// Infrastructure implementation for loading agent definitions from multiple
/// sources:
/// 1. Built-in agents (embedded in the application)
/// 2. Global custom agents (from ~/.forge/agents/ directory)
/// 3. Project-local agents (from .forge/agents/ directory in current working
///    directory)
///
/// ## Agent Precedence
/// When agents have duplicate IDs across different sources, the precedence
/// order is: **CWD (project-local) > Global custom > Built-in**
///
/// This means project-local agents can override global agents, and both can
/// override built-in agents.
///
/// ## Directory Resolution
/// - **Built-in agents**: Embedded in application binary
/// - **Global agents**: `~/forge/agents/*.md`
/// - **CWD agents**: `./.forge/agents/*.md` (relative to current working
///   directory)
///
/// Missing directories are handled gracefully and don't prevent loading from
/// other sources.
pub struct ForgeAgentRepository<I> {
    infra: Arc<I>,
}

impl<I> ForgeAgentRepository<I> {
    pub fn new(infra: Arc<I>) -> Self {
        Self { infra }
    }
}

impl<I: FileInfoInfra + EnvironmentInfra<Config = ForgeConfig> + DirectoryReaderInfra>
    ForgeAgentRepository<I>
{
    /// Load all agent definitions from all available sources with conflict
    /// resolution.
    async fn load_agents(&self) -> anyhow::Result<Vec<AgentDefinition>> {
        self.load_all_agents().await
    }

    /// Load all agent definitions from all available sources
    async fn load_all_agents(&self) -> anyhow::Result<Vec<AgentDefinition>> {
        // Load built-in agents (no path - will display as "BUILT IN")
        let mut agents = self.init_default().await?;

        // Load custom agents from global directory
        let dir = self.infra.get_environment().agent_path();
        let custom_agents = self.init_agent_dir(&dir).await?;
        agents.extend(custom_agents);

        // Load custom agents from CWD
        let dir = self.infra.get_environment().agent_cwd_path();
        let cwd_agents = self.init_agent_dir(&dir).await?;
        agents.extend(cwd_agents);

        // Handle agent ID conflicts by keeping the last occurrence
        // This gives precedence order: CWD > Global Custom > Built-in
        Ok(resolve_agent_conflicts(agents))
    }

    async fn init_default(&self) -> anyhow::Result<Vec<AgentDefinition>> {
        let config = self.infra.get_config()?;
        parse_agent_iter(BUILT_IN_AGENTS.into_iter(), &config)
    }

    async fn init_agent_dir(&self, dir: &std::path::Path) -> anyhow::Result<Vec<AgentDefinition>> {
        let config = self.infra.get_config()?;
        if !self.infra.exists(dir).await? {
            return Ok(vec![]);
        }

        // Use DirectoryReaderInfra to read all .md files in parallel
        let files = self
            .infra
            .read_directory_files(dir, Some("*.md"))
            .await
            .with_context(|| format!("Failed to read agents from: {}", dir.display()))?;

        let mut agents = Vec::new();
        for (path, content) in files {
            let mut agent = apply_subagent_tool_config(parse_agent_file(&content)?, &config)
                .with_context(|| format!("Failed to parse agent: {}", path.display()))?;

            // Store the file path
            agent.path = Some(path.display().to_string());
            agents.push(agent);
        }

        Ok(agents)
    }
}

/// Implementation function for resolving agent ID conflicts by keeping the last
/// occurrence. This implements the precedence order: CWD Custom > Global Custom
/// > Built-in
fn resolve_agent_conflicts(agents: Vec<AgentDefinition>) -> Vec<AgentDefinition> {
    use std::collections::HashMap;

    // Use HashMap to deduplicate by agent ID, keeping the last occurrence
    let mut agent_map: HashMap<String, AgentDefinition> = HashMap::new();

    for agent in agents {
        agent_map.insert(agent.id.to_string(), agent);
    }

    // Convert back to vector (order is not guaranteed but doesn't matter for
    // the service)
    agent_map.into_values().collect()
}

fn parse_agent_iter<I, Path: AsRef<str>, Content: AsRef<str>>(
    contents: I,
    config: &ForgeConfig,
) -> anyhow::Result<Vec<AgentDefinition>>
where
    I: Iterator<Item = (Path, Content)>,
{
    let mut agents = vec![];

    for (name, content) in contents {
        let agent = apply_subagent_tool_config(parse_agent_file(content.as_ref())?, config)
            .with_context(|| format!("Failed to parse agent: {}", name.as_ref()))?;

        agents.push(agent);
    }

    Ok(agents)
}

fn apply_subagent_tool_config(
    mut agent: AgentDefinition,
    config: &ForgeConfig,
) -> Result<AgentDefinition> {
    if !SUBAGENT_AWARE_AGENTS.contains(&agent.id.as_str()) {
        return Ok(agent);
    }

    let Some(tools) = agent.tools.as_mut() else {
        return Ok(agent);
    };

    tools.retain(|tool| !matches!(tool.as_str(), "task" | "sage"));

    if config.subagents {
        let insert_index = tools
            .iter()
            .position(|tool| tool.as_str() == "mcp_*")
            .unwrap_or(tools.len());
        tools.insert(insert_index, ToolName::new("task"));
    }

    Ok(agent)
}

/// Parse raw content into an AgentDefinition with YAML frontmatter
fn parse_agent_file(content: &str) -> Result<AgentDefinition> {
    // Parse the frontmatter using gray_matter with type-safe deserialization
    let gray_matter = Matter::<YAML>::new();
    let result = gray_matter.parse::<AgentDefinition>(content)?;

    // Extract the frontmatter
    let agent = result
        .data
        .context("Empty system prompt content")?
        .system_prompt(Template::new(result.content));

    Ok(agent)
}

#[async_trait::async_trait]
impl<F: FileInfoInfra + EnvironmentInfra<Config = ForgeConfig> + DirectoryReaderInfra>
    AgentRepository for ForgeAgentRepository<F>
{
    async fn get_agents(&self) -> anyhow::Result<Vec<forge_domain::Agent>> {
        let config = self.infra.get_config()?;
        let agent_defs = self.load_agents().await?;

        let session = config
            .session
            .clone()
            .ok_or(forge_domain::Error::NoDefaultSession)?;

        Ok(agent_defs
            .into_iter()
            .map(|def| {
                def.into_agent(
                    ProviderId::from(session.provider_id.clone()),
                    ModelId::from(session.model_id.clone()),
                )
            })
            .collect())
    }

    async fn get_agent_infos(&self) -> anyhow::Result<Vec<forge_domain::AgentInfo>> {
        let agent_defs = self.load_agents().await?;
        Ok(agent_defs
            .into_iter()
            .map(|def| forge_domain::AgentInfo {
                id: def.id,
                title: def.title,
                description: def.description,
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use forge_domain::AgentId;
    use insta::{assert_snapshot, assert_yaml_snapshot};
    use pretty_assertions::assert_eq;

    use super::*;

    #[tokio::test]
    async fn test_parse_basic_agent() {
        let content = forge_test_kit::fixture!("/src/fixtures/agents/basic.md").await;

        let actual = parse_agent_file(&content).unwrap();

        assert_eq!(actual.id.as_str(), "test-basic");
        assert_eq!(actual.title.as_ref().unwrap(), "Basic Test Agent");
        assert_eq!(
            actual.description.as_ref().unwrap(),
            "A simple test agent for basic functionality"
        );
        assert_eq!(
            actual.system_prompt.as_ref().unwrap().template,
            "This is a basic test agent used for testing fundamental functionality."
        );
    }

    #[tokio::test]
    async fn test_parse_advanced_agent() {
        let content = forge_test_kit::fixture!("/src/fixtures/agents/advanced.md").await;

        let actual = parse_agent_file(&content).unwrap();

        assert_eq!(actual.id.as_str(), "test-advanced");
        assert_eq!(actual.title.as_ref().unwrap(), "Advanced Test Agent");
        assert_eq!(
            actual.description.as_ref().unwrap(),
            "An advanced test agent with full configuration"
        );
    }

    #[test]
    fn test_parse_agent_file_renders_conditional_frontmatter_when_subagents_enabled() {
        let fixture = r#"---
id: "forge"
tools:
  - read
  - task
  - sage
  - mcp_*
---
Body keeps {{tool_names.read}} untouched.
"#;
        let config = ForgeConfig { subagents: true, ..Default::default() };

        let actual =
            apply_subagent_tool_config(parse_agent_file(fixture).unwrap(), &config).unwrap();

        assert_eq!(actual.id, AgentId::new("forge"));
        assert_eq!(
            actual.system_prompt.unwrap().template,
            "Body keeps {{tool_names.read}} untouched."
        );
        assert_yaml_snapshot!("parse_agent_file_subagents_enabled_tools", actual.tools);
    }

    #[test]
    fn test_parse_agent_file_renders_conditional_frontmatter_when_subagents_disabled() {
        let fixture = r#"---
id: "forge"
tools:
  - read
  - task
  - sage
  - mcp_*
---
Body keeps {{tool_names.read}} untouched.
"#;
        let config = ForgeConfig { subagents: false, ..Default::default() };

        let actual =
            apply_subagent_tool_config(parse_agent_file(fixture).unwrap(), &config).unwrap();

        assert_eq!(actual.id, AgentId::new("forge"));
        assert_snapshot!(
            "parse_agent_file_subagents_disabled_prompt",
            actual.system_prompt.unwrap().template
        );
        assert_yaml_snapshot!("parse_agent_file_subagents_disabled_tools", actual.tools);
    }

    #[test]
    fn test_parse_agent_file_preserves_runtime_user_prompt_variables() {
        let fixture = r#"---
id: "forge"
tools:
  - read
  - task
  - sage
  - mcp_*
user_prompt: |-
  <{{event.name}}>{{event.value}}</{{event.name}}>
  <system_date>{{current_date}}</system_date>
---
Body keeps {{tool_names.read}} untouched.
"#;

        let actual = parse_agent_file(fixture).unwrap();
        let actual_user_prompt = actual.user_prompt.clone().unwrap().template;

        assert_eq!(actual.id, AgentId::new("forge"));
        assert_snapshot!(
            "parse_agent_file_preserves_runtime_user_prompt_variables",
            actual_user_prompt
        );
        assert_yaml_snapshot!(
            "parse_agent_file_preserves_runtime_user_prompt_variables_tools",
            apply_subagent_tool_config(
                actual,
                &ForgeConfig { subagents: true, ..Default::default() }
            )
            .unwrap()
            .tools
        );
    }

    fn built_in_agents(config: &ForgeConfig) -> Vec<AgentDefinition> {
        parse_agent_iter(BUILT_IN_AGENTS.into_iter(), config).unwrap()
    }

    fn built_in_agent(id: &str, config: &ForgeConfig) -> AgentDefinition {
        built_in_agents(config)
            .into_iter()
            .find(|agent| agent.id.as_str() == id)
            .unwrap()
    }

    fn tool_names(agent: &AgentDefinition) -> Vec<String> {
        agent
            .tools
            .clone()
            .unwrap_or_default()
            .into_iter()
            .map(|tool| tool.as_str().to_string())
            .collect()
    }

    #[test]
    fn test_built_in_agents_include_helios() {
        let config = ForgeConfig { subagents: true, ..Default::default() };

        let mut actual: Vec<String> = built_in_agents(&config)
            .into_iter()
            .map(|agent| agent.id.to_string())
            .collect();
        actual.sort();

        let expected = vec!["forge", "helios", "muse", "sage"];
        assert_eq!(actual, expected);
    }

    #[test]
    fn test_helios_has_forge_tools_and_larger_budget() {
        let config = ForgeConfig { subagents: true, ..Default::default() };
        let forge = built_in_agent("forge", &config);

        let actual = built_in_agent("helios", &config);

        assert_eq!(actual.id, AgentId::new("helios"));
        assert_eq!(tool_names(&actual), tool_names(&forge));
        assert_eq!(actual.max_requests_per_turn, Some(1000));
        assert_eq!(actual.max_tool_failure_per_turn, Some(12));
        assert_eq!(forge.max_requests_per_turn, None);
        assert_eq!(forge.max_tool_failure_per_turn, None);
        assert!(actual.reasoning.unwrap().enabled.unwrap());
    }

    #[test]
    fn test_helios_prompt_keeps_working_within_permissions() {
        let config = ForgeConfig::default();

        let actual = built_in_agent("helios", &config)
            .system_prompt
            .unwrap()
            .template;

        assert!(actual.contains("## Persistence Protocol:"));
        assert!(actual.contains("**Permissions are final**"));
        assert!(actual.contains("**No fake green**"));
        assert!(actual.contains("## Final Report:"));
    }

    #[test]
    fn test_helios_task_tool_follows_subagents_config() {
        let enabled = ForgeConfig { subagents: true, ..Default::default() };
        let disabled = ForgeConfig { subagents: false, ..Default::default() };

        let actual_enabled = tool_names(&built_in_agent("helios", &enabled));
        let actual_disabled = tool_names(&built_in_agent("helios", &disabled));

        assert!(actual_enabled.contains(&"task".to_string()));
        assert!(!actual_disabled.contains(&"task".to_string()));
        assert!(actual_disabled.contains(&"shell".to_string()));
    }

    fn render_system_prompt(agent: &AgentDefinition) -> anyhow::Result<String> {
        let tool_names = tool_names(agent)
            .into_iter()
            .filter(|name| name != "mcp_*")
            .map(|name| (name.clone(), serde_json::Value::String(name)))
            .collect();
        let context = forge_domain::SystemContext { tool_names, ..Default::default() };
        forge_app::TemplateEngine::default()
            .render_template(agent.system_prompt.clone().unwrap(), &context)
    }

    #[test]
    fn test_helios_prompt_renders_with_and_without_subagents() {
        for subagents in [true, false] {
            let config = ForgeConfig { subagents, ..Default::default() };
            let fixture = built_in_agent("helios", &config);

            let actual = render_system_prompt(&fixture).unwrap();

            assert!(actual.contains("You are Helios"));
            assert!(actual.contains("Break the goal into concrete steps with todo_write"));
            assert_eq!(actual.contains("Use the task tool"), subagents);
            assert!(!actual.contains("{{"));
        }
    }

    /// Infra with no custom agent directories, so only built-ins load.
    struct BuiltInOnlyInfra {
        config: ForgeConfig,
    }

    impl EnvironmentInfra for BuiltInOnlyInfra {
        type Config = ForgeConfig;

        fn get_env_var(&self, _key: &str) -> Option<String> {
            None
        }

        fn get_env_vars(&self) -> std::collections::BTreeMap<String, String> {
            Default::default()
        }

        fn get_environment(&self) -> forge_domain::Environment {
            use fake::{Fake, Faker};
            Faker.fake()
        }

        fn get_config(&self) -> anyhow::Result<ForgeConfig> {
            Ok(self.config.clone())
        }

        async fn update_environment(
            &self,
            _ops: Vec<forge_domain::ConfigOperation>,
        ) -> anyhow::Result<()> {
            Ok(())
        }
    }

    #[async_trait::async_trait]
    impl FileInfoInfra for BuiltInOnlyInfra {
        async fn is_binary(&self, _path: &std::path::Path) -> anyhow::Result<bool> {
            Ok(false)
        }

        async fn is_file(&self, _path: &std::path::Path) -> anyhow::Result<bool> {
            Ok(false)
        }

        async fn exists(&self, _path: &std::path::Path) -> anyhow::Result<bool> {
            Ok(false)
        }

        async fn file_size(&self, _path: &std::path::Path) -> anyhow::Result<u64> {
            Ok(0)
        }
    }

    #[async_trait::async_trait]
    impl DirectoryReaderInfra for BuiltInOnlyInfra {
        async fn list_directory_entries(
            &self,
            _directory: &std::path::Path,
        ) -> anyhow::Result<Vec<(std::path::PathBuf, bool)>> {
            Ok(vec![])
        }

        async fn read_directory_files(
            &self,
            _directory: &std::path::Path,
            _pattern: Option<&str>,
        ) -> anyhow::Result<Vec<(std::path::PathBuf, String)>> {
            Ok(vec![])
        }
    }

    fn built_in_repository() -> ForgeAgentRepository<BuiltInOnlyInfra> {
        let config = ForgeConfig {
            session: Some(forge_config::ModelConfig::new("anthropic", "claude-test")),
            ..Default::default()
        };
        ForgeAgentRepository::new(std::sync::Arc::new(BuiltInOnlyInfra { config }))
    }

    #[tokio::test]
    async fn test_repository_lists_helios_for_selection() {
        let fixture = built_in_repository();

        let actual = fixture
            .get_agent_infos()
            .await
            .unwrap()
            .into_iter()
            .find(|info| info.id.as_str() == "helios")
            .unwrap();

        assert_eq!(
            actual.title.as_deref(),
            Some("Work autonomously until the task is verifiably done")
        );
    }

    #[tokio::test]
    async fn test_repository_loads_helios_with_session_model() {
        let fixture = built_in_repository();

        let actual = fixture
            .get_agents()
            .await
            .unwrap()
            .into_iter()
            .find(|agent| agent.id.as_str() == "helios")
            .unwrap();

        assert_eq!(actual.model, ModelId::new("claude-test"));
        assert_eq!(actual.provider, ProviderId::from("anthropic".to_string()));
        assert_eq!(actual.max_requests_per_turn, Some(1000));
        assert_eq!(actual.max_tool_failure_per_turn, Some(12));
    }
}

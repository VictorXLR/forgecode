use std::fmt::{Display, Formatter};
use std::path::Path;

use glob::Pattern;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::operation::PermissionOperation;

/// Rule for write operations with a glob pattern
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
pub struct WriteRule {
    pub write: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dir: Option<String>,
}

/// Rule for read operations with a glob pattern
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
pub struct ReadRule {
    pub read: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dir: Option<String>,
}

/// Rule for execute operations with a command pattern
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
pub struct ExecuteRule {
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dir: Option<String>,
}

/// Rule for network fetch operations with a URL pattern
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
pub struct Fetch {
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dir: Option<String>,
}

/// Rule for MCP tool calls with a pattern matched against the tool's name in
/// Forge's internal format, `mcp_{server}_tool_{tool}` (for example
/// `mcp_github_tool_*` covers every tool of the `github` server)
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
pub struct McpRule {
    pub mcp: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dir: Option<String>,
}

/// Rule for delegating tasks to another agent (a subagent) with a pattern
/// matched against the agent's id
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
pub struct AgentRule {
    pub agent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dir: Option<String>,
}

/// Rules that define what operations are covered by a policy
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum Rule {
    /// Rule for write operations with a glob pattern
    Write(WriteRule),
    /// Rule for read operations with a glob pattern
    Read(ReadRule),
    /// Rule for execute operations with a command pattern
    Execute(ExecuteRule),
    /// Rule for network fetch operations with a URL pattern
    Fetch(Fetch),
    /// Rule for MCP tool calls with a tool name pattern
    Mcp(McpRule),
    /// Rule for subagent delegation with an agent id pattern
    Agent(AgentRule),
}

impl Rule {
    /// Check if this rule matches the given operation
    pub fn matches(&self, operation: &PermissionOperation) -> bool {
        match (self, operation) {
            (Rule::Write(rule), PermissionOperation::Write { path, cwd, message: _ }) => {
                let pattern_matches = match_pattern(&rule.write, path);
                let dir = match &rule.dir {
                    Some(wd_pattern) => match_pattern(wd_pattern, cwd),
                    None => true, /* If no working directory pattern is specified, it matches any
                                   * directory */
                };
                pattern_matches && dir
            }
            (Rule::Read(rule), PermissionOperation::Read { path, cwd, message: _ }) => {
                let pattern_matches = match_pattern(&rule.read, path);
                let dir_matches = match &rule.dir {
                    Some(wd_pattern) => match_pattern(wd_pattern, cwd),
                    None => true, /* If no working directory pattern is specified, it matches any
                                   * directory */
                };
                pattern_matches && dir_matches
            }

            (Rule::Execute(rule), PermissionOperation::Execute { command: cmd, cwd }) => {
                let command_matches = match_pattern(&rule.command, cmd);
                let dir_matches = match &rule.dir {
                    Some(wd_pattern) => match_pattern(wd_pattern, cwd),
                    None => true, /* If no working directory pattern is specified, it matches any
                                   * directory */
                };
                command_matches && dir_matches
            }
            (Rule::Fetch(rule), PermissionOperation::Fetch { url, cwd, message: _ }) => {
                let url_matches = match_pattern(&rule.url, url);
                let dir_matches = match &rule.dir {
                    Some(wd_pattern) => match_pattern(wd_pattern, cwd),
                    None => true, /* If no working directory pattern is specified, it matches any
                                   * directory */
                };
                url_matches && dir_matches
            }
            (Rule::Mcp(rule), PermissionOperation::Mcp { tool, cwd, message: _ }) => {
                match_pattern(&rule.mcp, tool) && match_dir(rule.dir.as_deref(), cwd)
            }
            (Rule::Agent(rule), PermissionOperation::Agent { agent, cwd, message: _ }) => {
                match_pattern(&rule.agent, agent) && match_dir(rule.dir.as_deref(), cwd)
            }
            _ => false,
        }
    }
}

/// Matches an optional working directory pattern; no pattern matches any
/// directory
fn match_dir(pattern: Option<&str>, cwd: &Path) -> bool {
    pattern.is_none_or(|pattern| match_pattern(pattern, cwd))
}

/// Helper function to match a glob pattern against a path or string
fn match_pattern<P: AsRef<Path>>(pattern: &str, target: P) -> bool {
    match Pattern::new(pattern) {
        Ok(glob_pattern) => {
            let target_str = target.as_ref().to_string_lossy();
            glob_pattern.matches(&target_str)
        }
        Err(_) => false, // Invalid pattern doesn't match anything
    }
}

impl Display for WriteRule {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        if let Some(wd) = &self.dir {
            write!(f, "write '{}' in '{}'", self.write, wd)
        } else {
            write!(f, "write '{}'", self.write)
        }
    }
}

impl Display for ReadRule {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        if let Some(wd) = &self.dir {
            write!(f, "read '{}' in '{}'", self.read, wd)
        } else {
            write!(f, "read '{}'", self.read)
        }
    }
}

impl Display for ExecuteRule {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        if let Some(wd) = &self.dir {
            write!(f, "execute '{}' in '{}'", self.command, wd)
        } else {
            write!(f, "execute '{}'", self.command)
        }
    }
}

impl Display for Fetch {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        if let Some(wd) = &self.dir {
            write!(f, "fetch '{}' in '{}'", self.url, wd)
        } else {
            write!(f, "fetch '{}'", self.url)
        }
    }
}

impl Display for McpRule {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        if let Some(wd) = &self.dir {
            write!(f, "call MCP tool '{}' in '{}'", self.mcp, wd)
        } else {
            write!(f, "call MCP tool '{}'", self.mcp)
        }
    }
}

impl Display for AgentRule {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        if let Some(wd) = &self.dir {
            write!(f, "delegate to agent '{}' in '{}'", self.agent, wd)
        } else {
            write!(f, "delegate to agent '{}'", self.agent)
        }
    }
}

impl Display for Rule {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Rule::Write(rule) => write!(f, "{rule}"),
            Rule::Read(rule) => write!(f, "{rule}"),
            Rule::Execute(rule) => write!(f, "{rule}"),
            Rule::Fetch(rule) => write!(f, "{rule}"),
            Rule::Mcp(rule) => write!(f, "{rule}"),
            Rule::Agent(rule) => write!(f, "{rule}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use pretty_assertions::assert_eq;

    use super::*;

    fn fixture_write_operation() -> PermissionOperation {
        PermissionOperation::Write {
            path: PathBuf::from("src/main.rs"),
            cwd: PathBuf::from("/home/user/project"),
            message: "Create/overwrite file: src/main.rs".to_string(),
        }
    }

    fn fixture_patch_operation() -> PermissionOperation {
        PermissionOperation::Write {
            path: PathBuf::from("src/main.rs"),
            cwd: PathBuf::from("/home/user/project"),
            message: "Modify file: src/main.rs".to_string(),
        }
    }

    fn fixture_read_operation() -> PermissionOperation {
        PermissionOperation::Read {
            path: PathBuf::from("config/dev.yml"),
            cwd: PathBuf::from("/home/user/project"),
            message: "Read file: config/dev.yml".to_string(),
        }
    }

    fn fixture_execute_operation() -> PermissionOperation {
        PermissionOperation::Execute {
            command: "cargo build".to_string(),
            cwd: PathBuf::from("/home/user/project"),
        }
    }

    fn fixture_net_fetch_operation() -> PermissionOperation {
        PermissionOperation::Fetch {
            url: "https://api.example.com/data".to_string(),
            cwd: PathBuf::from("/home/user/project"),
            message: "Fetch content from URL: https://api.example.com/data".to_string(),
        }
    }

    #[test]
    fn test_rule_matches_write_operation() {
        let fixture = Rule::Write(WriteRule { write: "src/**/*.rs".to_string(), dir: None });
        let operation = fixture_write_operation();

        let actual = fixture.matches(&operation);

        assert_eq!(actual, true);
    }

    #[test]
    fn test_rule_matches_write_operation_with_patch_scenario() {
        let fixture = Rule::Write(WriteRule { write: "src/**/*.rs".to_string(), dir: None });
        let operation = fixture_patch_operation();

        let actual = fixture.matches(&operation);

        assert_eq!(actual, true);
    }

    #[test]
    fn test_rule_does_not_match_different_operation() {
        let fixture = Rule::Read(ReadRule { read: "config/*.yml".to_string(), dir: None });
        let operation = fixture_write_operation();

        let actual = fixture.matches(&operation);

        assert_eq!(actual, false);
    }

    #[test]
    fn test_match_pattern_exact_match() {
        let actual = match_pattern("src/main.rs", "src/main.rs");

        assert_eq!(actual, true);
    }

    #[test]
    fn test_match_pattern_glob_wildcard() {
        let actual = match_pattern("src/**/*.rs", "src/lib/main.rs");

        assert_eq!(actual, true);
    }

    #[test]
    fn test_match_pattern_no_match() {
        let actual = match_pattern("src/**/*.rs", "docs/readme.md");

        assert_eq!(actual, false);
    }

    #[test]
    fn test_execute_command_pattern_match() {
        let fixture = Rule::Execute(ExecuteRule { command: "cargo *".to_string(), dir: None });
        let operation = fixture_execute_operation();

        let actual = fixture.matches(&operation);

        assert_eq!(actual, true);
    }

    #[test]
    fn test_read_config_pattern_match() {
        let fixture = Rule::Read(ReadRule { read: "config/*.yml".to_string(), dir: None });
        let operation = fixture_read_operation();

        let actual = fixture.matches(&operation);

        assert_eq!(actual, true);
    }

    #[test]
    fn test_net_fetch_url_pattern_match() {
        let fixture =
            Rule::Fetch(Fetch { url: "https://api.example.com/*".to_string(), dir: None });
        let operation = fixture_net_fetch_operation();

        let actual = fixture.matches(&operation);

        assert_eq!(actual, true);
    }

    #[test]
    fn test_execute_working_directory_pattern_match() {
        let fixture = Rule::Execute(ExecuteRule {
            command: "cargo *".to_string(),
            dir: Some("/home/user/*".to_string()),
        });
        let operation = fixture_execute_operation();

        let actual = fixture.matches(&operation);

        assert_eq!(actual, true);
    }

    #[test]
    fn test_execute_working_directory_pattern_no_match() {
        let fixture = Rule::Execute(ExecuteRule {
            command: "cargo *".to_string(),
            dir: Some("/different/path/*".to_string()),
        });
        let operation = fixture_execute_operation();

        let actual = fixture.matches(&operation);

        assert_eq!(actual, false);
    }

    #[test]
    fn test_execute_no_working_directory_pattern_matches_any() {
        let fixture = Rule::Execute(ExecuteRule { command: "cargo *".to_string(), dir: None });
        let operation = fixture_execute_operation();

        let actual = fixture.matches(&operation);

        assert_eq!(actual, true);
    }

    fn fixture_mcp_operation() -> PermissionOperation {
        PermissionOperation::Mcp {
            tool: "mcp_github_tool_create_issue".to_string(),
            cwd: PathBuf::from("/home/user/project"),
            message: "Call MCP tool: `mcp_github_tool_create_issue`".to_string(),
        }
    }

    fn fixture_agent_operation() -> PermissionOperation {
        PermissionOperation::Agent {
            agent: "sage".to_string(),
            cwd: PathBuf::from("/home/user/project"),
            message: "Delegate a task to agent: `sage`".to_string(),
        }
    }

    #[test]
    fn test_mcp_rule_matches_server_wildcard() {
        let fixture = Rule::Mcp(McpRule { mcp: "mcp_github_tool_*".to_string(), dir: None });

        let actual = fixture.matches(&fixture_mcp_operation());

        assert_eq!(actual, true);
    }

    #[test]
    fn test_mcp_rule_does_not_match_other_server() {
        let fixture = Rule::Mcp(McpRule { mcp: "mcp_slack_tool_*".to_string(), dir: None });

        let actual = fixture.matches(&fixture_mcp_operation());

        assert_eq!(actual, false);
    }

    #[test]
    fn test_mcp_rule_respects_dir() {
        let fixture =
            Rule::Mcp(McpRule { mcp: "*".to_string(), dir: Some("/other/*".to_string()) });

        let actual = fixture.matches(&fixture_mcp_operation());

        assert_eq!(actual, false);
    }

    #[test]
    fn test_agent_rule_matches_agent_id() {
        let fixture = Rule::Agent(AgentRule { agent: "sage".to_string(), dir: None });

        let actual = fixture.matches(&fixture_agent_operation());

        assert_eq!(actual, true);
    }

    #[test]
    fn test_agent_rule_does_not_match_mcp_operation() {
        let fixture = Rule::Agent(AgentRule { agent: "*".to_string(), dir: None });

        let actual = fixture.matches(&fixture_mcp_operation());

        assert_eq!(actual, false);
    }

    #[test]
    fn test_file_and_command_rules_do_not_match_mcp_or_agent_operations() {
        let rules = [
            Rule::Read(ReadRule { read: "*".to_string(), dir: None }),
            Rule::Write(WriteRule { write: "*".to_string(), dir: None }),
            Rule::Execute(ExecuteRule { command: "*".to_string(), dir: None }),
            Rule::Fetch(Fetch { url: "*".to_string(), dir: None }),
        ];

        let actual: Vec<bool> = rules
            .iter()
            .flat_map(|rule| {
                [
                    rule.matches(&fixture_mcp_operation()),
                    rule.matches(&fixture_agent_operation()),
                ]
            })
            .collect();

        assert_eq!(actual, vec![false; 8]);
    }

    #[test]
    fn test_mcp_and_agent_rules_round_trip_through_yaml() {
        let yaml = "- mcp: mcp_github_tool_*\n- agent: sage\n  dir: /repo/*\n";

        let actual: Vec<Rule> = serde_yml::from_str(yaml).unwrap();

        let expected = vec![
            Rule::Mcp(McpRule { mcp: "mcp_github_tool_*".to_string(), dir: None }),
            Rule::Agent(AgentRule { agent: "sage".to_string(), dir: Some("/repo/*".to_string()) }),
        ];
        assert_eq!(actual, expected);
    }
}

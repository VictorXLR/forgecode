use std::path::PathBuf;

use crate::{AgentId, ToolName};

/// Operations that can be performed and need policy checking
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermissionOperation {
    /// Write operation to a file path
    Write {
        path: PathBuf,
        cwd: PathBuf,
        message: String,
    },
    /// Read operation from a file path
    Read {
        path: PathBuf,
        cwd: PathBuf,
        message: String,
    },
    /// Execute operation with a command string
    Execute { command: String, cwd: PathBuf },
    /// Network fetch operation with a URL
    Fetch {
        url: String,
        cwd: PathBuf,
        message: String,
    },
    /// Call to a tool provided by an MCP server. `tool` is the tool's
    /// registered name in Forge's internal format
    /// (`mcp_{server}_tool_{tool}`), whichever name style the model used.
    Mcp {
        tool: String,
        cwd: PathBuf,
        message: String,
    },
    /// Delegation of one or more tasks to another agent (a subagent), either
    /// through the `task` tool or by calling the agent as a tool.
    Agent {
        agent: String,
        cwd: PathBuf,
        message: String,
    },
}

/// Longest argument preview shown when asking the user to confirm an MCP call
const MCP_ARGUMENTS_PREVIEW_CHARS: usize = 200;

impl PermissionOperation {
    /// Builds the operation that the policy engine checks before an MCP tool
    /// call. Claude Code style names (`mcp__{server}__{tool}`) are converted
    /// to Forge's internal name (`mcp_{server}_tool_{tool}`), so one rule
    /// covers a tool whichever name style the model used.
    pub fn mcp_call(name: &ToolName, arguments: &str, cwd: PathBuf) -> Self {
        let tool = name
            .to_legacy_mcp_name()
            .unwrap_or_else(|| name.clone())
            .into_string();
        let arguments = arguments.trim();
        let message = if arguments.is_empty() || arguments == "{}" {
            format!("Call MCP tool: `{tool}`")
        } else {
            let mut preview: String = arguments
                .chars()
                .take(MCP_ARGUMENTS_PREVIEW_CHARS)
                .collect();
            if arguments.chars().count() > MCP_ARGUMENTS_PREVIEW_CHARS {
                preview.push('…');
            }
            format!("Call MCP tool: `{tool}` with arguments {preview}")
        };
        PermissionOperation::Mcp { tool, cwd, message }
    }

    /// Builds the operation that the policy engine checks before tasks are
    /// delegated to another agent.
    pub fn agent_delegation(agent: &AgentId, task_count: usize, cwd: PathBuf) -> Self {
        let agent = agent.as_str().to_string();
        let message = if task_count == 1 {
            format!("Delegate a task to agent: `{agent}`")
        } else {
            format!("Delegate {task_count} tasks to agent: `{agent}`")
        };
        PermissionOperation::Agent { agent, cwd, message }
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn test_mcp_call_uses_internal_name_for_claude_code_style_names() {
        let actual = PermissionOperation::mcp_call(
            &ToolName::new("mcp__github__create_issue"),
            "{}",
            PathBuf::from("/repo"),
        );
        let expected = PermissionOperation::Mcp {
            tool: "mcp_github_tool_create_issue".to_string(),
            cwd: PathBuf::from("/repo"),
            message: "Call MCP tool: `mcp_github_tool_create_issue`".to_string(),
        };
        assert_eq!(actual, expected);
    }

    #[test]
    fn test_mcp_call_keeps_internal_name_and_previews_arguments() {
        let actual = PermissionOperation::mcp_call(
            &ToolName::new("mcp_github_tool_create_issue"),
            r#"{"title":"bug"}"#,
            PathBuf::from("/repo"),
        );
        let expected = PermissionOperation::Mcp {
            tool: "mcp_github_tool_create_issue".to_string(),
            cwd: PathBuf::from("/repo"),
            message:
                r#"Call MCP tool: `mcp_github_tool_create_issue` with arguments {"title":"bug"}"#
                    .to_string(),
        };
        assert_eq!(actual, expected);
    }

    #[test]
    fn test_mcp_call_truncates_long_arguments() {
        let arguments = format!(r#"{{"body":"{}"}}"#, "x".repeat(500));
        let actual = PermissionOperation::mcp_call(
            &ToolName::new("mcp_fs_tool_write"),
            &arguments,
            PathBuf::from("/repo"),
        );
        let PermissionOperation::Mcp { message, .. } = actual else {
            panic!("expected an MCP operation");
        };
        let prefix = "Call MCP tool: `mcp_fs_tool_write` with arguments ";
        assert_eq!(
            message.chars().count(),
            prefix.len() + MCP_ARGUMENTS_PREVIEW_CHARS + 1
        );
        assert!(message.ends_with('…'));
    }

    #[test]
    fn test_agent_delegation_message_counts_tasks() {
        let single =
            PermissionOperation::agent_delegation(&AgentId::new("sage"), 1, PathBuf::from("/repo"));
        let many =
            PermissionOperation::agent_delegation(&AgentId::new("sage"), 3, PathBuf::from("/repo"));
        assert_eq!(
            single,
            PermissionOperation::Agent {
                agent: "sage".to_string(),
                cwd: PathBuf::from("/repo"),
                message: "Delegate a task to agent: `sage`".to_string(),
            }
        );
        assert_eq!(
            many,
            PermissionOperation::Agent {
                agent: "sage".to_string(),
                cwd: PathBuf::from("/repo"),
                message: "Delegate 3 tasks to agent: `sage`".to_string(),
            }
        );
    }
}

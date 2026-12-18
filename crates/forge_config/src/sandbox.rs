use derive_setters::Setters;
use fake::Dummy;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Where the agent's shell commands run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Dummy)]
#[serde(rename_all = "snake_case")]
pub enum SandboxRuntime {
    /// Commands run directly on the host, as before. The default.
    #[default]
    None,
    /// Commands run inside a smolvm microVM: a separate kernel, the working
    /// directory mounted in, and no network unless allowed below. Needs KVM on
    /// Linux, Hypervisor.framework on macOS, or the Windows Hypervisor
    /// Platform.
    Smolvm,
}

/// Isolation for the commands the agent runs with its shell tool.
///
/// Off unless `runtime` is set (or `forge --vm` is passed). Forge's own
/// housekeeping commands, such as listing git files, and commands you type
/// yourself with `!` keep running on the host.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, Dummy, Setters)]
#[serde(rename_all = "snake_case", default)]
#[setters(strip_option, into)]
pub struct SandboxConfig {
    /// Runtime that executes the agent's shell commands.
    pub runtime: SandboxRuntime,
    /// OCI image the microVM boots, e.g. `alpine:latest` or
    /// `rust:1-slim-bookworm`. Pick one with the tools your project needs.
    pub image: String,
    /// Shell inside the image used to run each command as `<shell> -c <cmd>`.
    pub shell: String,
    /// Allow outbound network access from the microVM. Off by default.
    pub network: bool,
    /// When non-empty, the microVM may reach only these hosts (a bare name
    /// also allows its subdomains). Implies `network = true`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub allow_hosts: Vec<String>,
    /// Virtual CPUs for the microVM; the engine default (4) when unset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpus: Option<u8>,
    /// Memory for the microVM in MiB; the engine default when unset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory_mib: Option<u32>,
}

impl Default for SandboxConfig {
    fn default() -> Self {
        Self {
            runtime: SandboxRuntime::None,
            image: "alpine:latest".to_string(),
            shell: "/bin/sh".to_string(),
            network: false,
            allow_hosts: Vec::new(),
            cpus: None,
            memory_mib: None,
        }
    }
}

impl SandboxConfig {
    /// Whether agent commands should run inside a microVM.
    pub fn is_enabled(&self) -> bool {
        self.runtime != SandboxRuntime::None
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::ConfigReader;

    fn read(toml: &str) -> crate::Result<Option<SandboxConfig>> {
        ConfigReader::default()
            .read_defaults()
            .read_toml(toml)
            .build()
            .map(|config| config.sandbox)
    }

    #[test]
    fn test_sandbox_is_off_by_default() {
        let actual = read("").unwrap();
        let expected = None;
        assert_eq!(actual, expected);
    }

    #[test]
    fn test_empty_table_is_disabled_with_defaults() {
        let actual = read("[sandbox]\n").unwrap().unwrap();
        let expected = SandboxConfig::default();
        assert_eq!(actual, expected);
        assert!(!actual.is_enabled());
    }

    #[test]
    fn test_smolvm_table_parses() {
        let fixture = r#"
[sandbox]
runtime = "smolvm"
image = "rust:1-slim-bookworm"
shell = "/bin/bash"
allow_hosts = ["crates.io", "static.crates.io"]
cpus = 2
memory_mib = 2048
"#;
        let actual = read(fixture).unwrap().unwrap();
        let expected = SandboxConfig::default()
            .runtime(SandboxRuntime::Smolvm)
            .image("rust:1-slim-bookworm")
            .shell("/bin/bash")
            .allow_hosts(vec![
                "crates.io".to_string(),
                "static.crates.io".to_string(),
            ])
            .cpus(2u8)
            .memory_mib(2048u32);
        assert_eq!(actual, expected);
        assert!(actual.is_enabled());
    }

    #[test]
    fn test_unknown_runtime_is_rejected() {
        let actual = read("[sandbox]\nruntime = \"docker\"\n");
        assert!(actual.is_err());
    }
}

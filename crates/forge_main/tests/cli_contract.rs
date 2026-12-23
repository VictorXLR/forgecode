//! Check the executable boundary, not just Clap's parsed fields.

use std::process::{Command, Output};

use bstr::ByteSlice;
use forge_domain::{CostPeriod, CostReport};
use pretty_assertions::assert_eq;

fn run(fixture: &tempfile::TempDir, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_forge"));
    command
        .env_clear()
        .env("HOME", fixture.path())
        .env("USERPROFILE", fixture.path())
        .env("FORGE_CONFIG", fixture.path().join(".forge"))
        .env("FORGE_TRACKER", "false")
        .current_dir(fixture.path())
        .args(args);
    for key in ["PATH", "SystemRoot"] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    command.output().unwrap()
}

// Set a session model for agent inspection without supplying a provider key.
fn configure_session(fixture: &tempfile::TempDir) {
    let config = fixture.path().join(".forge");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(
        config.join(".forge.toml"),
        "[session]\nprovider_id = \"openai\"\nmodel_id = \"gpt-6.3-astra\"\n",
    )
    .unwrap();
}

#[test]
fn public_help_paths_and_aliases_work() {
    let fixture = tempfile::tempdir().unwrap();
    for (args, expected) in [
        (&["--help"][..], "--agent"),
        (&["session", "show", "--help"][..], "--md"),
        (&["list", "tool", "--help"][..], "--agent"),
        (&["cost", "--help"][..], "--json"),
        (
            &["config", "set", "model", "--help"][..],
            "<PROVIDER> <MODEL>",
        ),
    ] {
        let actual = run(&fixture, args);
        assert_eq!(actual.status.code(), Some(0), "{args:?}");
        assert!(actual.stdout.to_str_lossy().contains(expected), "{args:?}");
    }
}

#[test]
fn helios_is_listed_and_its_tools_are_available() {
    let fixture = tempfile::tempdir().unwrap();
    configure_session(&fixture);
    let actual = run(&fixture, &["list", "agent", "--porcelain"]);
    assert_eq!(actual.status.code(), Some(0));
    assert!(actual.stdout.to_str_lossy().contains("helios"));

    let actual = run(
        &fixture,
        &["list", "tool", "--agent", "helios", "--porcelain"],
    );
    assert_eq!(actual.status.code(), Some(0));
    assert!(actual.stdout.to_str_lossy().contains("[✓] read"));

    let legacy = run(&fixture, &["list", "tools", "helios", "--porcelain"]);
    assert_eq!(legacy.status.code(), Some(0));
    assert!(legacy.stdout.to_str_lossy().contains("[✓] read"));

    let missing = run(&fixture, &["list", "tool"]);
    assert_eq!(missing.status.code(), Some(2));
    let conflicting = run(&fixture, &["list", "tool", "helios", "--agent", "sage"]);
    assert_eq!(conflicting.status.code(), Some(2));
}

#[test]
fn persistent_effort_round_trips_without_inference() {
    let fixture = tempfile::tempdir().unwrap();
    let actual = run(
        &fixture,
        &["config", "set", "reasoning-effort", "persistent"],
    );
    assert_eq!(actual.status.code(), Some(0), "{:?}", actual.stderr);

    let actual = run(&fixture, &["config", "get", "reasoning-effort"]);
    assert_eq!(actual.status.code(), Some(0));
    assert_eq!(actual.stdout.to_str_lossy().trim(), "persistent");
}

#[test]
fn parser_errors_and_runtime_errors_both_fail_the_command() {
    let fixture = tempfile::tempdir().unwrap();
    let actual = run(&fixture, &["--definitely-not-a-flag"]);
    assert_eq!(actual.status.code(), Some(2));
    assert!(
        actual
            .stderr
            .to_str_lossy()
            .contains("--definitely-not-a-flag")
    );

    let actual = run(
        &fixture,
        &[
            "session",
            "show",
            "123e4567-e89b-12d3-a456-426614174000",
            "--md",
        ],
    );
    assert!(actual.stderr.to_str_lossy().contains("not found"));
    assert_eq!(actual.status.code(), Some(1));
}

#[test]
fn cost_json_is_machine_readable_and_rejects_invalid_periods() {
    let fixture = tempfile::tempdir().unwrap();
    let actual = run(&fixture, &["cost", "24h", "--workspace", "--json"]);
    assert_eq!(actual.status.code(), Some(0), "{:?}", actual.stderr);
    let report: CostReport = serde_json::from_slice(&actual.stdout).unwrap();
    assert_eq!(
        (report.focused_period, report.workspace_scoped),
        (CostPeriod::Last24Hours, true)
    );

    let actual = run(&fixture, &["cost", "invalid-period", "--json"]);
    assert!(actual.stdout.is_empty());
    assert!(actual.stderr.to_str_lossy().contains("Invalid cost period"));
    assert_eq!(actual.status.code(), Some(1));
}

#[test]
fn directory_flag_selects_the_project_agent_directory() {
    let fixture = tempfile::tempdir().unwrap();
    configure_session(&fixture);
    let project = fixture.path().join("separate project");
    let agents = project.join(".forge/agents");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(
        agents.join("contract-agent.md"),
        "---\nid: contract-agent\n---\nFixture agent.\n",
    )
    .unwrap();

    let actual = run(&fixture, &["list", "agent", "--custom", "--porcelain"]);
    assert_eq!(actual.status.code(), Some(0));
    assert!(!actual.stdout.to_str_lossy().contains("contract-agent"));

    let actual = run(
        &fixture,
        &[
            "-C",
            project.to_str().unwrap(),
            "list",
            "agent",
            "--custom",
            "--porcelain",
        ],
    );
    assert_eq!(actual.status.code(), Some(0), "{:?}", actual.stderr);
    assert!(actual.stdout.to_str_lossy().contains("contract-agent"));
}

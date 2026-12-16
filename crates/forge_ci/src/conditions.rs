//! Shared `if:` conditions for generated workflows.

use gh_workflow::Expression;

/// The repository that owns releases, labels, bounties and the autofix.ci
/// app. Jobs that publish, label, close or push on behalf of the project only
/// run there, so forks get build, test and lint checks without side effects.
pub const UPSTREAM_REPOSITORY: &str = "tailcallhq/forgecode";

/// Expression text that is true only when running in the upstream repository.
pub fn is_upstream() -> String {
    format!("github.repository == '{UPSTREAM_REPOSITORY}'")
}

/// Expression text that is true only when running outside the upstream
/// repository (for example on a fork).
pub fn is_fork() -> String {
    format!("github.repository != '{UPSTREAM_REPOSITORY}'")
}

/// Condition for jobs and steps that must only run in the upstream repository.
pub fn upstream_only() -> Expression {
    Expression::new(is_upstream())
}

/// Condition for jobs and steps that must only run outside the upstream
/// repository.
pub fn fork_only() -> Expression {
    Expression::new(is_fork())
}

/// Combines `condition` with the upstream-only check.
pub fn upstream_and(condition: &str) -> Expression {
    Expression::new(format!("{} && {condition}", is_upstream()))
}

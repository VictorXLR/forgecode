use gh_workflow::generate::Generate;
use gh_workflow::*;

use crate::conditions::fork_only;

/// Generate the fork Pages workflow.
///
/// On a fork, deploys `site/` (the iSH install page and the `forge` install
/// script) to GitHub Pages whenever it changes on `main`, or on demand. The
/// repository's Pages source must be set to GitHub Actions, and the custom
/// domain (code.victorxlr.me) is set in the repository's Pages settings,
/// since Actions deployments ignore a CNAME file.
pub fn generate_fork_pages_workflow() {
    let deploy = Job::new("Deploy site")
        .cond(fork_only())
        .runs_on("ubuntu-latest")
        .permissions(
            Permissions::default()
                .contents(Level::Read)
                .pages(Level::Write)
                .id_token(Level::Write),
        )
        .environment(
            Environment::default()
                .name("github-pages")
                .url("${{ steps.deployment.outputs.page_url }}"),
        )
        .concurrency(Concurrency {
            group: "pages".to_string(),
            cancel_in_progress: Some(false),
            limit: None,
        })
        .add_step(Step::new("Checkout Code").uses("actions", "checkout", "v6"))
        .add_step(
            Step::new("Upload Pages Artifact")
                .uses("actions", "upload-pages-artifact", "v3")
                .add_with(("path", "site")),
        )
        .add_step(
            Step::new("Deploy to GitHub Pages")
                .uses("actions", "deploy-pages", "v4")
                .id("deployment"),
        );

    let workflow = Workflow::default()
        .name("Fork Pages")
        .on(Event {
            push: Some(Push::default().add_branch("main").add_path("site/**")),
            workflow_dispatch: Some(WorkflowDispatch::default()),
            ..Event::default()
        })
        .permissions(Permissions::default().contents(Level::Read))
        .add_job("deploy_site", deploy);

    Generate::new(workflow)
        .name("fork-pages.yml")
        .generate()
        .unwrap();
}

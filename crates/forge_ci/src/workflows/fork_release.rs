use gh_workflow::generate::Generate;
use gh_workflow::*;
use serde_json::json;

use crate::conditions::{fork_only, is_fork};

/// 32-bit x86 musl targets for iSH, the x86 Linux emulator on iPad and
/// iPhone. `i686` uses SSE2; `i586` avoids it, as a fallback for
/// instructions iSH does not emulate.
const ISH_TARGETS: [&str; 2] = ["i686-unknown-linux-musl", "i586-unknown-linux-musl"];

/// Files that can break the 32-bit build, so pull requests touching them
/// build it too.
const BUILD_PATHS: [&str; 6] = [
    "Cargo.lock",
    "Cargo.toml",
    "Cross.toml",
    "crates/forge_ci/**",
    "scripts/install-ish.sh",
    ".github/workflows/fork-release.yml",
];

/// Generate the fork release workflow.
///
/// On a fork, publishing a release builds static 32-bit musl binaries of
/// `forge` and attaches them, their SHA-256 checksums and the iSH install
/// script to the release. Pull requests that touch the build only build.
pub fn generate_fork_release_workflow() {
    let mut pull_request = PullRequest::default().add_branch("main");
    for path in BUILD_PATHS {
        pull_request = pull_request.add_path(path);
    }

    let on_release = format!("{} && github.event_name == 'release'", is_fork());

    let build = Job::new("Build ${{ matrix.target }}")
        .cond(fork_only())
        .runs_on("ubuntu-latest")
        .permissions(Permissions::default().contents(Level::Write))
        .strategy(Strategy {
            fail_fast: Some(false),
            max_parallel: None,
            matrix: Some(json!({ "target": ISH_TARGETS })),
        })
        .add_step(Step::new("Checkout Code").uses("actions", "checkout", "v6"))
        // protoc is installed in the cross image by Cross.toml pre-build commands.
        .add_step(
            Step::new("Build Binary")
                .uses("ClementTsang", "cargo-action", "v0.0.7")
                .add_with(("command", "build --release"))
                .add_with(("args", "--target ${{ matrix.target }} -p forge_main"))
                .add_with(("use-cross", "true"))
                .add_with(("cross-version", "0.2.5")),
        )
        .add_step(Step::new("Package Binary").run(
            "cp target/${{ matrix.target }}/release/forge forge-${{ matrix.target }}\n\
             sha256sum forge-${{ matrix.target }} > forge-${{ matrix.target }}.sha256\n\
             file forge-${{ matrix.target }}\n\
             cat forge-${{ matrix.target }}.sha256",
        ))
        .add_step(
            Step::new("Upload Artifact")
                .uses("actions", "upload-artifact", "v4")
                .add_with(("name", "forge-${{ matrix.target }}"))
                .add_with((
                    "path",
                    "forge-${{ matrix.target }}\nforge-${{ matrix.target }}.sha256",
                )),
        )
        .add_step(
            Step::new("Upload to Release")
                .uses("xresloader", "upload-to-github-release", "v1")
                .add_with(("release_id", "${{ github.event.release.id }}"))
                .add_with((
                    "file",
                    "forge-${{ matrix.target }};forge-${{ matrix.target }}.sha256",
                ))
                .add_with(("overwrite", "true"))
                .if_condition(Expression::new(on_release.clone())),
        );

    let installer = Job::new("Upload iSH installer")
        .cond(Expression::new(on_release))
        .runs_on("ubuntu-latest")
        .permissions(Permissions::default().contents(Level::Write))
        .add_step(Step::new("Checkout Code").uses("actions", "checkout", "v6"))
        .add_step(
            Step::new("Upload to Release")
                .uses("xresloader", "upload-to-github-release", "v1")
                .add_with(("release_id", "${{ github.event.release.id }}"))
                .add_with(("file", "scripts/install-ish.sh"))
                .add_with(("overwrite", "true")),
        );

    let workflow = Workflow::default()
        .name("Fork Release (iSH)")
        .on(Event {
            release: Some(Release { types: vec![ReleaseType::Published] }),
            pull_request: Some(pull_request),
            ..Event::default()
        })
        .permissions(Permissions::default().contents(Level::Write))
        .add_job("build_ish", build)
        .add_job("upload_installer", installer);

    Generate::new(workflow)
        .name("fork-release.yml")
        .generate()
        .unwrap();
}

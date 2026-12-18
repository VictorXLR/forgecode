//! Runs the agent's shell commands inside a microVM.
//!
//! [`VmSandbox`] owns one microVM per Forge process. The VM boots lazily on
//! the first agent command, mounts the working directory at the same absolute
//! path inside the guest (so paths the model sees stay valid), and is deleted
//! when the sandbox is dropped. The hypervisor work sits behind [`VmBackend`]
//! so the wiring can be tested without one; [`smolvm`] provides the real
//! backend.

#[cfg(feature = "smolvm")]
pub mod smolvm;

use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, bail};
use bstr::ByteSlice;
use forge_config::{SandboxConfig, SandboxRuntime};

/// Outbound network access granted to the guest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetworkAccess {
    /// No network device at all.
    Off,
    /// Any host.
    Open,
    /// Only these hosts (a bare name also allows its subdomains).
    AllowHosts(Vec<String>),
}

impl NetworkAccess {
    fn from_config(config: &SandboxConfig) -> Self {
        if !config.allow_hosts.is_empty() {
            NetworkAccess::AllowHosts(config.allow_hosts.clone())
        } else if config.network {
            NetworkAccess::Open
        } else {
            NetworkAccess::Off
        }
    }
}

/// Everything needed to boot the sandbox VM.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmSpec {
    /// Machine name, unique per Forge process.
    pub name: String,
    /// OCI image to boot.
    pub image: String,
    /// Host directory shared live into the guest.
    pub host_root: PathBuf,
    /// Absolute guest path where `host_root` appears.
    pub guest_root: String,
    pub network: NetworkAccess,
    pub cpus: Option<u8>,
    pub memory_mib: Option<u32>,
}

/// One command to run in the guest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmCommand {
    pub argv: Vec<String>,
    pub workdir: String,
    pub env: Vec<(String, String)>,
}

/// Output from a running guest command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VmEvent {
    Stdout(Vec<u8>),
    Stderr(Vec<u8>),
    Exit(i32),
    Error(String),
}

/// A command running in the guest.
pub struct VmProcess {
    /// Events in arrival order, ending after [`VmEvent::Exit`].
    pub events: Box<dyn Iterator<Item = VmEvent> + Send>,
    /// Stops the command and everything it started. Idempotent.
    pub kill: Arc<dyn Fn() + Send + Sync>,
}

/// A booted microVM.
pub trait Vm: Send + Sync {
    /// Starts a command. Blocking.
    fn spawn(&self, command: &VmCommand) -> anyhow::Result<VmProcess>;
    /// Stops and removes the machine. Blocking.
    fn delete(&self) -> anyhow::Result<()>;
}

/// Something that can boot microVMs on this host.
pub trait VmBackend: Send + Sync {
    /// Checks, without booting anything, that this host can run the VM, and
    /// explains how to fix it when it cannot.
    fn check_host(&self) -> anyhow::Result<()>;
    /// Creates and starts a machine. Blocking.
    fn boot(&self, spec: &VmSpec) -> anyhow::Result<Arc<dyn Vm>>;
}

/// Returns the backend for the configured runtime, or `None` when the
/// sandbox is off. A runtime this build cannot provide yields a backend that
/// refuses every command, so agent commands never fall back to the host.
pub fn backend_for(config: &SandboxConfig) -> Option<Arc<dyn VmBackend>> {
    match config.runtime {
        SandboxRuntime::None => None,
        #[cfg(feature = "smolvm")]
        SandboxRuntime::Smolvm => Some(Arc::new(smolvm::SmolvmBackend)),
        #[cfg(not(feature = "smolvm"))]
        SandboxRuntime::Smolvm => Some(Arc::new(UnavailableBackend(
            "This Forge build has no smolvm support (it was built without the `smolvm` \
             feature), so `sandbox.runtime = \"smolvm\"` cannot be used."
                .to_string(),
        ))),
    }
}

/// A backend that can never run, with the reason why.
#[cfg_attr(feature = "smolvm", allow(dead_code))]
struct UnavailableBackend(String);

impl VmBackend for UnavailableBackend {
    fn check_host(&self) -> anyhow::Result<()> {
        bail!("{}", self.0)
    }

    fn boot(&self, _spec: &VmSpec) -> anyhow::Result<Arc<dyn Vm>> {
        bail!("{}", self.0)
    }
}

/// Checks that the configured sandbox can run on this host. Succeeds
/// immediately when the sandbox is off. Call this at startup so a missing
/// hypervisor is reported before the first prompt rather than on the first
/// command.
pub fn check_host(config: &SandboxConfig) -> anyhow::Result<()> {
    match backend_for(config) {
        Some(backend) => backend.check_host(),
        None => Ok(()),
    }
}

/// Guest path where `host_root` is mounted: the same path for a Unix-style
/// absolute host path, `/workspace` otherwise (e.g. a Windows drive path).
fn guest_root_for(host_root: &Path) -> String {
    match host_root.to_str() {
        Some(path) if path.starts_with('/') => match path.trim_end_matches('/') {
            "" => "/".to_string(),
            trimmed => trimmed.to_string(),
        },
        _ => "/workspace".to_string(),
    }
}

/// Removes `.` and resolves `..` without touching the filesystem.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// A process-unique machine name.
fn machine_name() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or_default();
    format!("forge-{}-{:08x}", std::process::id(), nanos)
}

/// Runs agent commands inside one lazily booted microVM.
pub struct VmSandbox {
    backend: Arc<dyn VmBackend>,
    spec: VmSpec,
    shell: String,
    vm: tokio::sync::Mutex<Option<Arc<dyn Vm>>>,
}

impl VmSandbox {
    /// Creates a sandbox that mounts `host_root` (the session's working
    /// directory) into the guest. Nothing boots until the first command.
    pub fn new(backend: Arc<dyn VmBackend>, config: &SandboxConfig, host_root: PathBuf) -> Self {
        let host_root = normalize(&host_root);
        let spec = VmSpec {
            name: machine_name(),
            image: config.image.clone(),
            guest_root: guest_root_for(&host_root),
            host_root,
            network: NetworkAccess::from_config(config),
            cpus: config.cpus,
            memory_mib: config.memory_mib,
        };
        Self {
            backend,
            spec,
            shell: config.shell.clone(),
            vm: tokio::sync::Mutex::new(None),
        }
    }

    /// The spec the VM boots with.
    pub fn spec(&self) -> &VmSpec {
        &self.spec
    }

    /// Builds the guest command for `command` run from `working_dir`, which
    /// must be inside the mounted directory.
    pub fn command(
        &self,
        command: &str,
        working_dir: &Path,
        env: Vec<(String, String)>,
    ) -> anyhow::Result<VmCommand> {
        let working_dir = if working_dir.is_absolute() {
            normalize(working_dir)
        } else {
            normalize(&self.spec.host_root.join(working_dir))
        };
        let Ok(relative) = working_dir.strip_prefix(&self.spec.host_root) else {
            bail!(
                "The sandbox only mounts {}, so commands cannot run in {}. Run the command \
                 from inside the project directory.",
                self.spec.host_root.display(),
                working_dir.display()
            );
        };
        let mut workdir = self.spec.guest_root.clone();
        for part in relative.components() {
            if let Component::Normal(part) = part {
                if !workdir.ends_with('/') {
                    workdir.push('/');
                }
                workdir.push_str(&part.to_string_lossy());
            }
        }
        Ok(VmCommand {
            argv: vec![self.shell.clone(), "-c".to_string(), command.to_string()],
            workdir,
            env,
        })
    }

    /// Checks that this host can run the VM.
    pub fn check_host(&self) -> anyhow::Result<()> {
        self.backend.check_host()
    }

    /// Returns the running VM, booting it on first use.
    async fn vm(&self) -> anyhow::Result<Arc<dyn Vm>> {
        let mut slot = self.vm.lock().await;
        if let Some(vm) = slot.as_ref() {
            return Ok(vm.clone());
        }
        let backend = self.backend.clone();
        let spec = self.spec.clone();
        tracing::info!(name = %spec.name, image = %spec.image, "Booting sandbox VM");
        let vm = tokio::task::spawn_blocking(move || {
            backend.check_host()?;
            backend.boot(&spec)
        })
        .await
        .context("Sandbox VM boot task failed")?
        .with_context(|| format!("Failed to start the {} sandbox VM", self.spec.image))?;
        *slot = Some(vm.clone());
        Ok(vm)
    }

    /// Runs `command` in the guest, streaming output to the writers as it
    /// arrives. Returns the exit code and the full stdout and stderr. If the
    /// returned future is dropped (for example on a tool timeout) the guest
    /// command is killed.
    pub async fn run<O, E>(
        &self,
        command: &str,
        working_dir: &Path,
        env: Vec<(String, String)>,
        stdout: O,
        stderr: E,
    ) -> anyhow::Result<(Option<i32>, Vec<u8>, Vec<u8>)>
    where
        O: Write + Send + 'static,
        E: Write + Send + 'static,
    {
        let command = self.command(command, working_dir, env)?;
        let vm = self.vm().await?;
        tracing::info!(command = ?command.argv, workdir = %command.workdir, "Executing command in sandbox VM");
        let process = tokio::task::spawn_blocking(move || vm.spawn(&command))
            .await
            .context("Sandbox exec task failed")??;

        let guard = KillOnDrop(Some(process.kill.clone()));
        let events = process.events;
        let result = tokio::task::spawn_blocking(move || pump(events, stdout, stderr))
            .await
            .context("Sandbox output task failed")?;
        guard.disarm();
        result
    }
}

impl std::fmt::Debug for VmSandbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VmSandbox")
            .field("spec", &self.spec)
            .finish()
    }
}

impl Drop for VmSandbox {
    fn drop(&mut self) {
        if let Some(vm) = self.vm.get_mut().take() {
            tracing::info!(name = %self.spec.name, "Deleting sandbox VM");
            if let Err(error) = vm.delete() {
                tracing::warn!(name = %self.spec.name, %error, "Failed to delete sandbox VM");
            }
        }
    }
}

/// Kills the guest command when the owning future is dropped early.
struct KillOnDrop(Option<Arc<dyn Fn() + Send + Sync>>);

impl KillOnDrop {
    fn disarm(mut self) {
        self.0 = None;
    }
}

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        if let Some(kill) = self.0.take() {
            kill();
        }
    }
}

/// Drains guest events into the writers, carrying split UTF-8 codepoints
/// across chunks the same way the host executor does.
fn pump<O: Write, E: Write>(
    events: Box<dyn Iterator<Item = VmEvent> + Send>,
    mut stdout: O,
    mut stderr: E,
) -> anyhow::Result<(Option<i32>, Vec<u8>, Vec<u8>)> {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let mut out_pending = Vec::new();
    let mut err_pending = Vec::new();
    let mut exit = None;
    for event in events {
        match event {
            VmEvent::Stdout(chunk) => write_chunk(&mut stdout, &mut out, &mut out_pending, &chunk)?,
            VmEvent::Stderr(chunk) => write_chunk(&mut stderr, &mut err, &mut err_pending, &chunk)?,
            VmEvent::Exit(code) => exit = Some(code),
            VmEvent::Error(message) => bail!("Sandbox VM command failed: {message}"),
        }
    }
    flush_pending(&mut stdout, &out_pending)?;
    flush_pending(&mut stderr, &err_pending)?;
    Ok((exit, out, err))
}

fn write_chunk<W: Write>(
    writer: &mut W,
    buffer: &mut Vec<u8>,
    pending: &mut Vec<u8>,
    chunk: &[u8],
) -> io::Result<()> {
    buffer.extend_from_slice(chunk);
    let mut working = std::mem::take(pending);
    working.extend_from_slice(chunk);
    *pending = crate::executor::write_lossy_utf8(writer, &working)?;
    writer.flush()
}

fn flush_pending<W: Write>(writer: &mut W, pending: &[u8]) -> io::Result<()> {
    if !pending.is_empty() {
        writer.write_all(pending.to_str_lossy().as_bytes())?;
        writer.flush()?;
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use pretty_assertions::assert_eq;

    use super::*;

    /// Records what it is asked to do and replays canned events.
    #[derive(Default)]
    pub(crate) struct FakeBackend {
        pub host_error: Option<String>,
        pub events: Vec<VmEvent>,
        pub boots: AtomicUsize,
        pub booted: Mutex<Vec<VmSpec>>,
        pub spawned: Arc<Mutex<Vec<VmCommand>>>,
        pub deleted: Arc<AtomicBool>,
    }

    struct FakeVm {
        events: Vec<VmEvent>,
        spawned: Arc<Mutex<Vec<VmCommand>>>,
        deleted: Arc<AtomicBool>,
    }

    impl Vm for FakeVm {
        fn spawn(&self, command: &VmCommand) -> anyhow::Result<VmProcess> {
            self.spawned.lock().unwrap().push(command.clone());
            Ok(VmProcess {
                events: Box::new(self.events.clone().into_iter()),
                kill: Arc::new(|| {}),
            })
        }

        fn delete(&self) -> anyhow::Result<()> {
            self.deleted.store(true, Ordering::SeqCst);
            Ok(())
        }
    }

    impl VmBackend for FakeBackend {
        fn check_host(&self) -> anyhow::Result<()> {
            match &self.host_error {
                Some(message) => bail!("{message}"),
                None => Ok(()),
            }
        }

        fn boot(&self, spec: &VmSpec) -> anyhow::Result<Arc<dyn Vm>> {
            self.boots.fetch_add(1, Ordering::SeqCst);
            self.booted.lock().unwrap().push(spec.clone());
            Ok(Arc::new(FakeVm {
                events: self.events.clone(),
                spawned: self.spawned.clone(),
                deleted: self.deleted.clone(),
            }))
        }
    }

    pub(crate) fn smolvm_config() -> SandboxConfig {
        SandboxConfig::default().runtime(SandboxRuntime::Smolvm)
    }

    fn fixture(backend: Arc<FakeBackend>) -> VmSandbox {
        VmSandbox::new(backend, &smolvm_config(), PathBuf::from("/home/me/project"))
    }

    #[test]
    fn test_network_off_by_default() {
        let actual = NetworkAccess::from_config(&smolvm_config());
        let expected = NetworkAccess::Off;
        assert_eq!(actual, expected);
    }

    #[test]
    fn test_network_open_when_enabled() {
        let actual = NetworkAccess::from_config(&smolvm_config().network(true));
        let expected = NetworkAccess::Open;
        assert_eq!(actual, expected);
    }

    #[test]
    fn test_allow_hosts_limit_network_even_when_open() {
        let config = smolvm_config()
            .network(true)
            .allow_hosts(vec!["crates.io".to_string()]);
        let actual = NetworkAccess::from_config(&config);
        let expected = NetworkAccess::AllowHosts(vec!["crates.io".to_string()]);
        assert_eq!(actual, expected);
    }

    #[test]
    fn test_spec_mounts_working_dir_at_same_path() {
        let config = smolvm_config()
            .image("rust:1-slim")
            .cpus(2u8)
            .memory_mib(1024u32);
        let sandbox = VmSandbox::new(
            Arc::new(FakeBackend::default()),
            &config,
            PathBuf::from("/home/me/project/./"),
        );
        let actual = sandbox.spec().clone();
        let expected = VmSpec {
            name: actual.name.clone(),
            image: "rust:1-slim".to_string(),
            host_root: PathBuf::from("/home/me/project"),
            guest_root: "/home/me/project".to_string(),
            network: NetworkAccess::Off,
            cpus: Some(2),
            memory_mib: Some(1024),
        };
        assert_eq!(actual, expected);
        assert!(
            actual
                .name
                .starts_with(&format!("forge-{}-", std::process::id()))
        );
    }

    #[test]
    fn test_guest_root_for_non_unix_path_is_workspace() {
        let actual = guest_root_for(Path::new("C:\\Users\\me\\project"));
        let expected = "/workspace".to_string();
        assert_eq!(actual, expected);
    }

    #[test]
    fn test_command_maps_subdirectory_and_wraps_in_shell() {
        let sandbox = fixture(Arc::new(FakeBackend::default()));
        let actual = sandbox
            .command(
                "cargo test",
                Path::new("/home/me/project/crates/../crates/core"),
                vec![("A".to_string(), "1".to_string())],
            )
            .unwrap();
        let expected = VmCommand {
            argv: vec![
                "/bin/sh".to_string(),
                "-c".to_string(),
                "cargo test".to_string(),
            ],
            workdir: "/home/me/project/crates/core".to_string(),
            env: vec![("A".to_string(), "1".to_string())],
        };
        assert_eq!(actual, expected);
    }

    #[test]
    fn test_command_relative_working_dir_is_inside_mount() {
        let sandbox = fixture(Arc::new(FakeBackend::default()));
        let actual = sandbox
            .command("ls", Path::new("."), vec![])
            .unwrap()
            .workdir;
        let expected = "/home/me/project".to_string();
        assert_eq!(actual, expected);
    }

    #[test]
    fn test_command_outside_mount_is_refused() {
        let sandbox = fixture(Arc::new(FakeBackend::default()));
        let actual = sandbox
            .command("ls", Path::new("/home/me/project/../other"), vec![])
            .unwrap_err()
            .to_string();
        assert!(actual.contains("only mounts /home/me/project"), "{actual}");
        assert!(actual.contains("/home/me/other"), "{actual}");
    }

    #[tokio::test]
    async fn test_run_boots_once_streams_output_and_deletes_on_drop() {
        let backend = Arc::new(FakeBackend {
            events: vec![
                VmEvent::Stdout(b"hel".to_vec()),
                VmEvent::Stdout(b"lo \xC3".to_vec()),
                VmEvent::Stdout(b"\xA9\n".to_vec()),
                VmEvent::Stderr(b"warn\n".to_vec()),
                VmEvent::Exit(3),
            ],
            ..Default::default()
        });
        let sandbox = fixture(backend.clone());
        let printed = Arc::new(Mutex::new(Vec::new()));

        let first = sandbox
            .run(
                "echo",
                Path::new("/home/me/project"),
                vec![],
                SharedBuf(printed.clone()),
                io::sink(),
            )
            .await
            .unwrap();
        let _second = sandbox
            .run(
                "echo",
                Path::new("/home/me/project"),
                vec![],
                io::sink(),
                io::sink(),
            )
            .await
            .unwrap();

        let actual = (
            first,
            printed.lock().unwrap().clone(),
            backend.boots.load(Ordering::SeqCst),
        );
        let expected = (
            (Some(3), "hello é\n".as_bytes().to_vec(), b"warn\n".to_vec()),
            "hello é\n".as_bytes().to_vec(),
            1,
        );
        assert_eq!(actual, expected);

        assert!(!backend.deleted.load(Ordering::SeqCst));
        drop(sandbox);
        assert!(backend.deleted.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn test_run_reports_host_problem_before_booting() {
        let backend = Arc::new(FakeBackend {
            host_error: Some("/dev/kvm does not exist".to_string()),
            ..Default::default()
        });
        let sandbox = fixture(backend.clone());

        let actual = sandbox
            .run(
                "echo",
                Path::new("/home/me/project"),
                vec![],
                io::sink(),
                io::sink(),
            )
            .await
            .unwrap_err();

        assert!(
            format!("{actual:#}").contains("/dev/kvm does not exist"),
            "{actual:#}"
        );
        assert_eq!(backend.boots.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn test_run_surfaces_stream_errors() {
        let backend = Arc::new(FakeBackend {
            events: vec![VmEvent::Error("machine stopped".to_string())],
            ..Default::default()
        });
        let sandbox = fixture(backend);

        let actual = sandbox
            .run(
                "echo",
                Path::new("/home/me/project"),
                vec![],
                io::sink(),
                io::sink(),
            )
            .await
            .unwrap_err()
            .to_string();

        assert!(actual.contains("machine stopped"), "{actual}");
    }

    #[test]
    fn test_kill_on_drop_kills_unless_disarmed() {
        let killed = Arc::new(AtomicUsize::new(0));
        let counter = killed.clone();
        let kill: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        });

        drop(KillOnDrop(Some(kill.clone())));
        KillOnDrop(Some(kill)).disarm();

        assert_eq!(killed.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn test_backend_for_none_is_off() {
        let actual = backend_for(&SandboxConfig::default()).is_none();
        assert!(actual);
        assert!(check_host(&SandboxConfig::default()).is_ok());
    }

    #[test]
    fn test_unavailable_backend_refuses() {
        let fixture = UnavailableBackend("no smolvm here".to_string());
        let actual = fixture.check_host().unwrap_err().to_string();
        let expected = "no smolvm here".to_string();
        assert_eq!(actual, expected);
    }

    /// A writer tests can read back.
    pub(crate) struct SharedBuf(pub Arc<Mutex<Vec<u8>>>);

    impl Write for SharedBuf {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
}

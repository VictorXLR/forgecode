//! [`VmBackend`] backed by smolvm through the `smolmachines` SDK.
//!
//! The SDK drives a local `smolvm` engine: the one on `PATH` (or named by the
//! `SMOLVM` environment variable) when its version matches, otherwise a
//! matching release it downloads once and caches. Set
//! `SMOLMACHINES_NO_DOWNLOAD=1` to forbid that download.

use std::sync::Arc;

use smolmachines::{ErrorKind, ExecEvent, ExecOptions, Machine, MachineBuilder, Mount};

use super::{NetworkAccess, Vm, VmBackend, VmCommand, VmEvent, VmProcess, VmSpec};

/// Boots sandbox VMs with smolvm.
pub struct SmolvmBackend;

/// Turns an SDK error into one that says what to do about it.
fn explain(error: smolmachines::Error) -> anyhow::Error {
    let hint = match error.kind() {
        ErrorKind::KvmUnavailable => {
            "smolvm needs KVM on Linux. Enable virtualization (or nested virtualization on a \
             cloud VM), load the kvm module and make sure this user can open /dev/kvm, or turn \
             the sandbox off with `sandbox.runtime = \"none\"`."
        }
        ErrorKind::HypervisorUnavailable => {
            "smolvm needs a hypervisor: Hypervisor.framework on macOS (Apple Silicon) or the \
             Windows Hypervisor Platform on Windows. Enable it, or turn the sandbox off with \
             `sandbox.runtime = \"none\"`."
        }
        ErrorKind::NotSupported => {
            "smolvm has no engine for this platform. Set SMOLVM to a `smolvm` binary built for \
             this host, or turn the sandbox off with `sandbox.runtime = \"none\"`."
        }
        _ => "",
    };
    if hint.is_empty() {
        anyhow::anyhow!("smolvm: {error}")
    } else {
        anyhow::anyhow!(
            "smolvm cannot run on this host: {}\n{hint}",
            error.message()
        )
    }
}

/// The SDK builder for `spec`.
pub(crate) fn builder(spec: &VmSpec) -> MachineBuilder {
    let mount = Mount::new(
        spec.host_root.to_string_lossy().into_owned(),
        spec.guest_root.clone(),
    );
    let mut builder = Machine::builder(spec.name.clone())
        .image(spec.image.clone())
        .mount(mount)
        .workdir(spec.guest_root.clone());
    builder = match &spec.network {
        NetworkAccess::Off => builder.network(false),
        NetworkAccess::Open => builder.network(true),
        NetworkAccess::AllowHosts(hosts) => {
            hosts.iter().fold(builder.network(true), |builder, host| {
                builder.allow_host(host.clone())
            })
        }
    };
    if let Some(cpus) = spec.cpus {
        builder = builder.cpus(cpus);
    }
    if let Some(memory) = spec.memory_mib {
        builder = builder.memory_mib(memory);
    }
    builder
}

impl VmBackend for SmolvmBackend {
    fn check_host(&self) -> anyhow::Result<()> {
        smolmachines::local_availability().map_err(explain)
    }

    fn boot(&self, spec: &VmSpec) -> anyhow::Result<Arc<dyn Vm>> {
        let machine = builder(spec).create().map_err(explain)?;
        if let Err(error) = machine.start() {
            let _ = machine.delete();
            return Err(explain(error));
        }
        Ok(Arc::new(SmolvmMachine { machine }))
    }
}

struct SmolvmMachine {
    machine: Machine,
}

impl Vm for SmolvmMachine {
    fn spawn(&self, command: &VmCommand) -> anyhow::Result<VmProcess> {
        let options = command.env.iter().fold(
            ExecOptions::new().workdir(command.workdir.clone()),
            |options, (k, v)| options.env(k.clone(), v.clone()),
        );
        let stream = self
            .machine
            .exec_stream(command.argv.clone(), options)
            .map_err(explain)?;
        let kill = stream.kill_handle();
        let events = stream.map(|event| match event {
            ExecEvent::Stdout(chunk) => VmEvent::Stdout(chunk),
            ExecEvent::Stderr(chunk) => VmEvent::Stderr(chunk),
            ExecEvent::Exit(code) => VmEvent::Exit(code),
            ExecEvent::Error(message) => VmEvent::Error(message),
        });
        Ok(VmProcess {
            events: Box::new(events),
            kill: Arc::new(move || kill.kill()),
        })
    }

    fn delete(&self) -> anyhow::Result<()> {
        self.machine.delete().map_err(explain)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use pretty_assertions::assert_eq;
    use smolmachines::MachineConfig;

    use super::*;

    fn spec(network: NetworkAccess) -> VmSpec {
        VmSpec {
            name: "forge-test".to_string(),
            image: "alpine:latest".to_string(),
            host_root: PathBuf::from("/home/me/project"),
            guest_root: "/home/me/project".to_string(),
            network,
            cpus: Some(2),
            memory_mib: Some(1024),
        }
    }

    fn expected(network: bool) -> MachineConfig {
        Machine::builder("forge-test")
            .image("alpine:latest")
            .mount(Mount::new("/home/me/project", "/home/me/project"))
            .workdir("/home/me/project")
            .network(network)
            .cpus(2)
            .memory_mib(1024)
            .build()
    }

    #[test]
    fn test_builder_has_no_network_by_default() {
        let actual = builder(&spec(NetworkAccess::Off)).build();
        assert_eq!(format!("{actual:?}"), format!("{:?}", expected(false)));
    }

    #[test]
    fn test_builder_open_network() {
        let actual = builder(&spec(NetworkAccess::Open)).build();
        assert_eq!(format!("{actual:?}"), format!("{:?}", expected(true)));
    }

    #[test]
    fn test_builder_allow_list() {
        let fixture = spec(NetworkAccess::AllowHosts(vec!["crates.io".to_string()]));
        let actual = builder(&fixture).build();
        let expected = Machine::builder("forge-test")
            .image("alpine:latest")
            .mount(Mount::new("/home/me/project", "/home/me/project"))
            .workdir("/home/me/project")
            .network(true)
            .allow_host("crates.io")
            .cpus(2)
            .memory_mib(1024)
            .build();
        assert_eq!(format!("{actual:?}"), format!("{expected:?}"));
    }

    /// Runs the real SDK host check. On a Linux host without `/dev/kvm` (like
    /// most CI and cloud runners) it must refuse with the KVM explanation.
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    #[test]
    fn test_real_host_check_without_kvm_is_explained() {
        if std::path::Path::new("/dev/kvm").exists() {
            return;
        }
        let actual = SmolvmBackend.check_host().unwrap_err().to_string();
        assert!(actual.contains("/dev/kvm"), "{actual}");
        assert!(actual.contains("smolvm needs KVM on Linux"), "{actual}");
    }

    #[test]
    fn test_kvm_error_explains_the_fix() {
        let fixture =
            smolmachines::Error::new(ErrorKind::KvmUnavailable, "/dev/kvm does not exist");
        let actual = explain(fixture).to_string();
        assert!(actual.contains("/dev/kvm does not exist"), "{actual}");
        assert!(actual.contains("sandbox.runtime = \"none\""), "{actual}");
    }
}

# Running agent commands in a microVM

Forge can run the commands the agent issues with its shell tool inside a
[smolvm](https://github.com/smol-machines/smolvm) microVM instead of directly on
your machine. The VM has its own kernel, sees only your project directory, and
has no network unless you allow it.

It is off by default. Nothing changes for you unless you turn it on.

## Turning it on

For one session:

```bash
forge --vm
```

Or for every session, in `~/.forge/.forge.toml`:

```toml
[sandbox]
runtime = "smolvm"
```

Or through the environment: `FORGE_SANDBOX__RUNTIME=smolvm`.

## Settings

```toml
[sandbox]
runtime = "smolvm"              # "none" (default) or "smolvm"
image = "rust:1-slim-bookworm"  # any OCI image; default "alpine:latest"
shell = "/bin/bash"             # shell inside the image; default "/bin/sh"
network = false                 # true allows any host; default false
allow_hosts = ["crates.io", "static.crates.io", "github.com"]  # only these hosts (implies network)
cpus = 2                        # default: engine default (4)
memory_mib = 4096               # default: engine default
```

Pick an image that has the tools your project needs (compilers, git, package
managers). The default `alpine:latest` is small and fast to boot but has only
BusyBox tools.

## What runs where

| Runs inside the VM | Stays on the host |
|--------------------|-------------------|
| Commands the agent (and its subagents) run with the shell tool | Forge's own housekeeping (listing git files, finding `AGENTS.md`) |
| | Commands you type yourself with `!` |
| | File reads, writes and patches made by Forge's file tools |

The session's working directory is shared live into the VM at the same absolute
path, so paths the agent sees stay valid, and changes the agent makes there show
up on your disk straight away. A command whose working directory is outside that
folder is refused. Environment variables the agent asks to forward are copied
from your environment into the command.

One VM boots on the agent's first command and is reused for the rest of the
session, so packages installed inside it persist until Forge exits. The VM is
deleted when Forge exits; a crash can leave one behind, named `forge-<pid>-...`,
which `smolvm machine ls` and `smolvm machine delete --name <name>` clean up.

## Host requirements

- Linux x86_64 or aarch64 with KVM (`/dev/kvm` readable and writable by you), glibc 2.34+
- macOS on Apple Silicon (Hypervisor.framework)
- Windows x86_64 with the Windows Hypervisor Platform enabled

Forge checks this at startup when the sandbox is on and stops with an
explanation if the host cannot run it. It never falls back to running agent
commands on the host.

The `smolmachines` SDK drives a local `smolvm` engine: an installed `smolvm` of
the matching version, the binary named by the `SMOLVM` environment variable, or
otherwise a matching release it downloads once from the smolvm GitHub releases
and caches. Set `SMOLMACHINES_NO_DOWNLOAD=1` to forbid that download.

smolvm support sits behind the `smolvm` cargo feature of `forge_infra`, on by
default. A build without it stops with an error when the sandbox is turned on,
instead of running commands on the host.

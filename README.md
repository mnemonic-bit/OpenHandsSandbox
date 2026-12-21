# OpenHandsSandbox

Run **Agent Canvas**, the official OpenHands web UI, on rootless Podman. The Canvas container also runs **Agent Server**, which starts a separate Agent Server container for each Docker conversation through a Docker-compatible policy proxy.

## Install and run

On Linux, install rootless Podman with Netavark (tested with Podman 5.8.11) and Podman Compose (tested with 1.6.0). On macOS or Windows, run the stack in a Linux VM or WSL, respectively. To build from a checkout, install Rust 1.89 or newer. Enable the engine socket as the same unprivileged user who will run OpenHandsSandbox:

```sh
systemctl --user enable --now podman.socket
cargo install --locked --path .
openhands-sandbox up
openhands-sandbox status
openhands-sandbox logs
openhands-sandbox down
```

From a checkout, you can also run `cargo run --locked -- up` (or `down`, `status`, `logs`). The binary bundles the Compose files, policies, and image build contexts, so the installed command works outside the checkout. It builds missing local images, waits for Canvas and Agent Server, and prints the URL (default: <http://127.0.0.1:3000/canvas/>). Set `OPENHANDS_PORT` to change the port. For a custom engine socket, project name, or state location, use `--engine-socket`, `--project-name`, or `--state-dir`; repeat those options for subsequent commands.

The [Rust builds workflow](.github/workflows/rust.yml) uploads release binaries for Linux, macOS, and Windows. The Unix policy proxy is built for Linux and macOS; the Windows launcher supports CLI help and directs operators to WSL for running the stack.

The workspace defaults to `~/openhands-workspace` and is created on first launch. Use `--workload-data` to select another user-owned directory, separate from the project state. New default conversation workspaces are individual directories under that root. Canvas session keys, conversation state and proxy audit logs persist under `${XDG_STATE_HOME:-$HOME/.local/state}/openhands-sandbox/podman/<project>` across `down`. If Canvas prompts for its local session key, read it from `canvas/agent-canvas/api-key.txt` under that project directory. Do not share the key. Configure a model provider in Canvas to run an agent turn.

## Use Devin CLI in Agent Canvas

The sandbox includes Devin CLI in each Docker conversation runtime on Linux x86-64 and ARM64. No host CLI installation is needed. When upgrading a running sandbox, run `openhands-sandbox down` before `up`. The launcher tags the proxy, Canvas, and runtime images by their bundled build context, so changed images are rebuilt even if older versions are cached. Conversation state is preserved.

1. In Canvas, open **Agents**, set **Agent** to **ACP** and **Preset** to **Custom**, then set **Command** to `devin acp`.
2. In **Settings → Secrets**, add the credential as a global secret named `WINDSURF_API_KEY`, the environment variable [Devin CLI ACP reads](https://docs.devin.ai/cli/reference/commands#devin-acp). If the profile limits which secrets are passed to the agent, allow that secret for the Devin profile. Do not put the credential in the command. A host-side login is not copied into the conversation runtime.
3. Save and start a new conversation. Existing conversations retain the agent they started with.

## Security boundary

- Only the proxy has the raw engine socket. Canvas uses the proxy's Unix socket; the runtime has neither socket. Runtime creation is restricted to the pinned sandbox runtime image and the project's runtime name prefix. The proxy disables privileged mode, drops Linux capabilities, applies `no-new-privileges`, and denies host PID and Docker exec requests.
- Runtimes use the project's isolated Netavark bridge, with no published runtime ports or alternate network attachment. The bridge provides DNS for Canvas to reach runtimes by container name and allows outbound connections for model providers. It is shared within the project, not a network security boundary between its conversations. Keep the Canvas port bound to host loopback.
- The proxy sees the approved roots read-only at the same absolute paths as the host. It allows only canonical descendants of the workspace, conversation data, and runtime data roots, not the roots themselves, the Canvas key directory, or the engine socket. Agent Server picks the individual directories attached to each runtime. Treat Canvas and the engine owner as trusted.
- **Residual mount risk:** the proxy validates a path before Podman resolves it; it does not pin the directory to an open file descriptor. Do not allow untrusted local users to rename or replace the approved roots or their mount-source ancestors. Keep approved roots free of host submounts and other data you do not intend to make available to runtimes. On SELinux hosts, use container-accessible labels on the approved storage.
- CPU limits are applied when the rootless service has the CPU cgroup controller delegated. Memory and process limits still depend on the host's controller support.

See [Feature 0003](FEATURES/feature-0003-agent-canvas.md) for verification commands and [the glossary](GLOSSARY.md) for terminology.

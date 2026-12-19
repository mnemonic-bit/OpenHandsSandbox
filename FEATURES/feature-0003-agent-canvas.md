# Feature 0003 · Agent Canvas on rootless Podman

## Goal

`openhands-sandbox up` starts Agent Canvas and prints its local URL only after the web UI and Agent Server are reachable. `down` stops the stack without deleting persistent state. `status` and `logs` display Compose service status and logs.

## Implementation

- The Canvas image is derived from `ghcr.io/openhands/agent-canvas:1.57.0`. Its Agent Server launches the pinned `ghcr.io/openhands/agent-server:1.73.1-python` image through the policy proxy.
- The runtime network is a per-project Netavark bridge with bridge isolation enabled. Canvas reaches the conversation runtime by name; runtime ports are not published. Only the UI is published, on IPv4 loopback.
- The proxy is built from checksum-verified ChainSafe v0.6.0 source. Its optional runtime policy reserves a name prefix and checks the inspected image before lifecycle operations. It checks approved bind descendants with canonical path resolution; [the README](../README.md#security-boundary) explains the remaining check/use risk.
- Each default workspace is a separate child of the operator's workspace directory. Runtime home and conversation state use separate per-conversation binds. Canvas settings, session keys and runtime control state are not mounted into runtimes.

## Verification

```sh
docker compose config --quiet
podman build --target test proxy
TEST_ROOTLESS_ENGINE=podman python3 -m unittest discover -s tests -v
```

The Canvas test starts the stack, checks the UI over HTTP, creates a conversation without making an LLM request, verifies its runtime is on the expected network with no published ports, releases it through Agent Server, and checks the proxy audit log for create, start and stop. It does not verify a model turn or render the browser UI.

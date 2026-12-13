# Feature 0002 · Rootless container engine support

## Goal

The operator can start the policy-gated workload stack under an unprivileged Linux account with one Compose file. Rootless Podman is the default and is required for the first release. Rootless Docker can be selected explicitly and earns support by passing the same acceptance suite. The selected rootless engine runs the parent and its sibling workloads on the same host.

This feature extends [Feature 0001](feature-0001-policy-gated-docker-out-of-docker.md). Its policy rules remain the acceptance baseline. This feature makes the rootless engine and workload data directory configurable. See the [glossary](../GLOSSARY.md) for shared terminology.

## Launch and preflight

- The operator starts the rootless engine's API service before running the launcher.
- The launcher selects rootless Podman by default and accepts an explicit Docker selection. Both selections use the same checked-in Compose file, with the engine socket passed through configuration.
- Before starting Compose, the launcher verifies that the configured path is a reachable engine socket for the selected rootless engine. A missing engine socket produces engine-specific setup instructions. An access error identifies the engine socket or project storage directory that needs attention.
- A known Docker incompatibility stops startup, identifies the blocker, and recommends switching to rootless Podman. Engine selection stays explicit after a failure.

## Socket boundary and storage

```text
parent → proxy socket → policy proxy → engine socket
```

- Of the Compose services, only the policy proxy receives the engine socket mount. The parent keeps `DOCKER_HOST=unix:///run/docker-socket-policy/docker-socket-policy.sock` for either engine.
- The launcher prepares project storage, which includes the shared directory for the proxy socket and its lock file and a separate audit-log directory. The non-root policy proxy can write to both. The parent receives access to the shared proxy socket directory.
- The launcher verifies that the policy proxy can connect to the engine socket while preserving its existing permissions. Normal startup runs under the operator's account and uses unprivileged containers. Stopping the policy proxy cuts off the parent's access to the engine API.

## Workload data directory

The operator selects a user-owned host directory. The launcher checks that the workload policy permits that exact source as a read-write bind to `/mnt/data/projects` inside the workload. The workload can write to the workload data directory using the rootless engine's user mapping. The allowlist applies to both Docker CLI bind forms, `-v` and `--mount`.

## Acceptance criteria

Use the same end-to-end suite with either engine. The suite uses the selected engine for Compose, host inspection, and cleanup, and exercises the Docker-compatible API through the parent.

1. Default selection starts the stack on rootless Podman. An explicit Docker selection uses the configured engine socket for rootless Docker when that engine is supported. A missing or inaccessible engine socket stops Compose startup with the corresponding diagnostic. A known Docker incompatibility produces the Podman recommendation.
2. The policy proxy starts as non-root with writable project storage. Inspection confirms that only the policy proxy receives the engine socket mount and that the parent's existing `DOCKER_HOST` reaches the proxy socket. Stopping the policy proxy makes a Docker API request from the still-running parent fail.
3. The parent pulls an allowed image and starts a workload through the policy proxy. The selected rootless engine can inspect the same container ID, and the workload exits successfully. A test file written under `/mnt/data/projects` is visible in the workload data directory.
4. The workload policy checks from Feature 0001 pass. The policy proxy rejects an image outside the allowlist, unapproved bind sources submitted in either bind form, requests for `SYS_ADMIN` or the host PID namespace, and attempts to exec into a workload. A request for privileged mode can succeed only when the resulting workload is unprivileged, and the policy proxy applies `no-new-privileges`.

## Release verification

Record an end-to-end pass on a clean rootless Linux environment, including the engine and Compose provider versions. The first release requires a recorded rootless Podman pass. Claim Docker support after a recorded rootless Docker pass against the same criteria. Rootful runs can help diagnose problems. CI automation is deferred.

On 2026-12-04, all seven tests passed on Debian 12 x86-64 with rootless Podman 4.3.1, Netavark 1.4.0, and Podman Compose 1.6.0. The suite started with an empty container list and pulled the parent and workload images. The published v0.6.0 proxy image was preloaded by its GitHub-listed digest because the sandbox clock prevented normal GHCR certificate validation. Docker Compose v2.40.3 passed configuration validation. Rootless Docker end-to-end verification is pending. [Published proxy image](https://github.com/orgs/ChainSafe/packages/container/docker-socket-policy-rs/1388801300?tag=v0.6.0)

## Running the stack

Run the [launcher](../launch.py) from a Linux account configured for rootless containers. It requires Python 3.9 or later and PyYAML. For Podman, use a release that supports `keep-id:uid=65532,gid=65532` and a Compose provider with `userns_mode` and `group_add` support, such as `podman-compose` 1.6.0. Enable the API socket and choose a directory owned by your account.

```sh
systemctl --user enable --now podman.socket
mkdir -p "$HOME/workload-data"
python3 launch.py up --workload-data "$HOME/workload-data"
python3 launch.py down
```

Use `--engine docker` for both commands to try rootless Docker with Docker Compose v2. Start the user Docker service first. The non-root policy proxy needs the rootless Docker socket to grant write access to the engine account's primary group. The launcher checks this before starting Compose. Use `--engine-socket` when the selected engine listens at a custom path.

The launcher renders the workload policy into private project storage under `${XDG_STATE_HOME:-$HOME/.local/state}/workload-policy`. It changes only the source of the read-write bind to `/mnt/data/projects`. Use the resolved host path as the source in either `-v` or `--mount`. On an SELinux-enforcing host, the workload data directory must already have a container-accessible label. Use the same `--project-name`, `--state-dir`, and `--engine-socket` overrides when bringing the project down.

## Running the acceptance suite

Start the selected engine's API service, then run the suite as the same unprivileged user. The suite creates disposable project storage and a workload data directory. On an SELinux-enforcing host, use a `TMPDIR` that supplies container-accessible labels for the workload data directory.

```sh
podman version
podman-compose --version
TEST_ROOTLESS_ENGINE=podman python3 -m unittest discover -s tests -v
```

For Docker, record `docker version` and `docker compose version` and set `TEST_ROOTLESS_ENGINE=docker`. Set `TEST_ENGINE_SOCKET` for a custom engine socket. Run the suite against a daemon where the workload name `workload` is available.

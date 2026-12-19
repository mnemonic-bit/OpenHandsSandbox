# Feature 0001 · Policy-gated Docker out of Docker

## Goal

This feature describes the exact-name, exact-mount regression fixture in [tests/policy-compose.yml](../tests/policy-compose.yml). The main stack runs Agent Canvas with the opt-in runtime policy described in [Feature 0003](feature-0003-agent-canvas.md).

An application running in the `parent` container can start workload containers on the same Docker Engine and host. Workloads are siblings of the parent. The host daemon handles their creation and lifecycle.

## Socket boundary

```text
parent → shared Unix socket → policy proxy → host Docker socket → Docker Engine
```

The policy proxy is the only service with the host's `/var/run/docker.sock` mounted. The parent uses `DOCKER_HOST` to reach the proxy's Unix socket in a shared volume. The proxy evaluates requests against the workload policy before forwarding permitted requests to the daemon. If the proxy is unavailable, the parent loses Docker access. The proxy and daemon are trusted components.

## Acceptance criteria

1. The host observes two Compose services. The parent has only the shared socket volume mounted, and the proxy has both the shared volume and the host Docker socket. The parent can query the Docker server through its configured endpoint.
2. The parent can pull tagged `alpine` and `busybox` images. An Alpine workload named `workload`, as covered by the policy, can be created and started through the proxy. It completes successfully and is visible by the same container ID on the host daemon. The proxy rejects creation from an image outside the allowlist with HTTP 403.
3. A workload can use the configured read-write bind of `/mnt/data/projects` at the same path. The proxy returns HTTP 403 for bind sources outside the allowlist, whether submitted using `-v` or `--mount`.
4. The proxy applies `no-new-privileges`. A create request that asks for privileged mode can succeed only with privileged mode disabled on the resulting container. Requests for `SYS_ADMIN` or the host PID namespace return HTTP 403.
5. Requests to execute a command in an existing workload through the proxy return HTTP 403.

## Verification

Run the [Python integration test](../tests/test_docker_out_of_docker.py) from the repository root on a Linux host with Python 3, Docker Engine listening on `/var/run/docker.sock`, and Docker Compose v2. The account running the test needs access to that socket. Create `/mnt/data/projects` on the host before running the test, allow access to the configured image registries, and ensure the container name `workload` is available on that daemon.

```sh
python3 -m unittest discover -s tests -v
```

The suite creates a disposable Compose project, starts only the normal workload, and removes its own containers and project volumes. An unexpected acceptance of a disallowed create request leaves a stopped container for cleanup.

## Current implementation status

Compose pins the Rust proxy to v0.6.0. This release supports the Unix listener and socket group option, accepts Docker's image-pull query parameters, and checks both bind formats and restricted `HostConfig` fields. Lifecycle requests require a container covered by the policy. [Proxy v0.6.0 documentation](https://github.com/ChainSafe/docker-socket-policy/blob/v0.6.0/README.md)

A standalone v0.6.0 proxy forwarded `/_ping` and `/version` to Podman 4.3.1 through a temporary Unix socket. The packaged proxy runs as UID 65532 and needs access to the host engine socket. A separate check as UID 65532 confirmed that the proxy fails to start if the shared socket directory is root-owned and unwritable by that user. Compose startup and the full integration suite still need verification on a Docker host. [Rust image definition](https://github.com/ChainSafe/docker-socket-policy/blob/v0.6.0/rs/Dockerfile)

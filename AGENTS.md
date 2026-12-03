# Repository guidance

This repository is a Docker Compose example for launching containers through a Docker socket policy proxy.

This sandbox provides Podman. Here, `docker` invokes Podman and `docker compose` invokes Podman Compose. Run the Docker validation and smoke checks on a Docker host with `/var/run/docker.sock` available.

- Start with [docker-compose.yml](docker-compose.yml) for changes to service wiring, socket access, or mounts. Keep the host Docker socket mounted only in `docker-socket-policy`. The `parent` service connects through the proxy socket configured in `DOCKER_HOST`.
- Start with [policies/workload.yaml](policies/workload.yaml) for changes to image permissions, container security options, or workload mounts. Keep changes to any of these permissions explicit in the diff.
- Read [GLOSSARY.md](GLOSSARY.md) when naming or describing the parent, workload, or workload policy.
- Run `docker compose config --quiet` after changing the Compose file.
- Read the [feature spec](FEATURES/feature-0001-policy-gated-docker-out-of-docker.md) for the socket boundary, acceptance criteria, and status of the pinned proxy. Run the integration suite there when changing socket access or workload permissions.

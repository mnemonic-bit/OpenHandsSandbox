#!/usr/bin/env python3
"""Start the policy-gated stack on a local rootless container engine."""

import argparse
import fcntl
import hashlib
import json
import os
import shlex
import stat
import subprocess
import sys
import tempfile
import time
from contextlib import contextmanager
from pathlib import Path
from urllib.error import URLError
from urllib.request import ProxyHandler, build_opener

import yaml

ROOT = Path(__file__).resolve().parent
WORKLOAD_TARGET = "/mnt/data/projects"
RUNTIME_IMAGE = "ghcr.io/openhands/agent-server:1.73.1-python"


class LaunchError(Exception):
    pass


class Project:
    def __init__(self, engine, engine_socket, state_dir, name, *, canvas=True):
        runtime_dir = Path(
            os.environ.get("XDG_RUNTIME_DIR", f"/run/user/{os.getuid()}")
        )
        default_socket = "podman/podman.sock" if engine == "podman" else "docker.sock"
        self.socket = (
            (engine_socket or runtime_dir / default_socket).expanduser().resolve()
        )
        self.engine_name = engine
        self.name = name
        self.canvas = canvas
        self.state_dir = state_dir.expanduser().resolve()
        self.storage = self.state_dir / engine / name
        self.socket_dir = self.storage / "socket"
        self.log_dir = self.storage / "logs"
        self.policy_dir = self.storage / "policies"
        self.app_dir = self.storage / "canvas"
        project_key = hashlib.sha256(
            f"{self.socket}:{self.storage}".encode()
        ).hexdigest()[:16]
        self.runtime_prefix = f"openhands-{project_key}-"
        self.env = os.environ.copy()
        for key in (
            "DOCKER_CONTEXT",
            "DOCKER_API_VERSION",
            "CONTAINER_CONNECTION",
            "PODMAN_USERNS",
        ):
            self.env.pop(key, None)
        endpoint = f"unix://{self.socket}"
        self.env.update(
            CONTAINER_HOST=endpoint,
            DOCKER_HOST=endpoint,
            DSP_ENGINE_SOCKET=str(self.socket),
            DSP_POLICY_DIR=str(self.policy_dir),
            DSP_SOCKET_STORAGE=str(self.socket_dir),
            DSP_LOG_STORAGE=str(self.log_dir),
            DSP_PROXY_USERNS="keep-id:uid=65532,gid=65532"
            if engine == "podman"
            else "",
            DSP_POLICY_DIGEST="checked-in",
            DSP_SOCKET_GROUP="2375",
            DSP_ENGINE_GROUP="65532" if engine == "podman" else "0",
            DSP_PROXY_SECURITY_OPT="no-new-privileges:true",
            DSP_PARENT_MOUNT_MODE="ro",
            DSP_APP_STORAGE=str(self.app_dir),
            DSP_RUNTIME_PREFIX=self.runtime_prefix,
            DSP_NETWORK_NAME=f"openhands-{project_key}-runtime",
        )
        self.engine = (engine,)
        provider = (
            ("podman-compose", "--in-pod=false")
            if engine == "podman"
            else ("docker", "compose")
        )
        compose_file = "docker-compose.yml" if canvas else "tests/policy-compose.yml"
        self.compose = (*provider, "-f", str(ROOT / compose_file), "-p", name)

    def run(self, *command, timeout=30, check=True):
        result = subprocess.run(
            command,
            cwd=ROOT,
            env=self.env,
            capture_output=True,
            text=True,
            timeout=timeout,
            check=False,
        )
        if check and result.returncode:
            raise LaunchError(
                f"{shlex.join(command)} failed:\n{result.stderr}{result.stdout}".strip()
            )
        return result

    def preflight(self, *, starting=True):
        if os.getuid() == 0:
            raise LaunchError(
                "Run the launcher as the unprivileged account that owns the engine."
            )
        setup = (
            "Run systemctl --user enable --now podman.socket, or start podman system service."
            if self.engine_name == "podman"
            else "Set up rootless Docker and start it with systemctl --user start docker."
        )
        try:
            socket_stat = self.socket.stat()
        except FileNotFoundError as error:
            raise LaunchError(
                f"Missing {self.engine_name} engine socket {self.socket}. {setup}"
            ) from error
        except OSError as error:
            raise LaunchError(
                f"Cannot access engine socket {self.socket}: {error}"
            ) from error

        if not stat.S_ISSOCK(socket_stat.st_mode) or socket_stat.st_uid != os.getuid():
            raise LaunchError(
                f"Expected a Unix socket owned by this account at {self.socket}. {setup}"
            )

        info_format = "json" if self.engine_name == "podman" else "{{json .}}"
        info = self.run(*self.engine, "info", "--format", info_format, check=False)
        if info.returncode:
            raise LaunchError(
                f"Cannot reach the {self.engine_name} engine at {self.socket}. {setup}\n{info.stderr}".strip()
            )
        details = json.loads(info.stdout)
        if self.engine_name == "podman":
            security = details.get("host", {}).get("security", {})
            rootless = security.get("rootless")
            controllers = details.get("host", {}).get("cgroupControllers", [])
            self.env["DSP_CPU_CONTROLLER"] = "true" if "cpu" in controllers else "false"
            if security.get("selinuxEnabled"):
                self.env.update(
                    DSP_PROXY_SECURITY_OPT="label=disable", DSP_PARENT_MOUNT_MODE="ro,z"
                )
        else:
            rootless = any(
                "name=rootless" in option.split(",")
                for option in details.get("SecurityOptions", [])
            )
        if not rootless:
            raise LaunchError(
                f"{self.socket} does not serve the selected rootless {self.engine_name} engine."
            )

        # In Docker's rootless user namespace the account's primary group maps
        # to GID 0. The non-root proxy joins that group to connect to the socket.
        if (
            starting
            and self.engine_name == "docker"
            and not (
                socket_stat.st_gid == os.getegid()
                and socket_stat.st_mode & stat.S_IWGRP
            )
        ):
            raise LaunchError(
                f"The non-root policy proxy needs group write access to {self.socket} "
                "through the engine account's primary group. Use rootless Podman."
            )

    @contextmanager
    def locked_storage(self):
        try:
            self.storage.mkdir(mode=0o700, parents=True, exist_ok=True)
            directory = os.open(
                self.storage, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW
            )
        except OSError as error:
            raise LaunchError(
                f"Cannot open project storage {self.storage}: {error}"
            ) from error
        try:
            attributes = os.fstat(directory)
            if attributes.st_uid != os.getuid() or attributes.st_mode & 0o077:
                raise LaunchError(
                    f"Project storage must be private to this account: {self.storage}"
                )
            try:
                fcntl.flock(directory, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError as error:
                raise LaunchError(
                    f"Another launcher is using project storage {self.storage}."
                ) from error
            yield
        finally:
            os.close(directory)

    def prepare(self, workload_data):
        data = workload_data.expanduser().resolve(strict=not self.canvas)
        if (
            data.is_relative_to(self.state_dir)
            or self.state_dir.is_relative_to(data)
            or self.socket.is_relative_to(data)
        ):
            raise LaunchError(
                f"Workload data directory overlaps project storage or the engine socket: {data}"
            )
        if self.canvas:
            data.mkdir(mode=0o700, parents=True, exist_ok=True)
        if (
            not data.is_dir()
            or data.stat().st_uid != os.getuid()
            or not os.access(data, os.W_OK | os.X_OK)
        ):
            raise LaunchError(
                f"Workload data directory must be owned and writable by this account: {data}"
            )
        for path in (self.storage, self.socket, data):
            if ":" in str(path):
                raise LaunchError(f"Bind mount paths cannot contain a colon: {path}")

        if self.canvas:
            roots = (self.app_dir / "conversations", self.app_dir / "runtime-data")
            for path in (self.app_dir, *roots):
                path.mkdir(mode=0o700, exist_ok=True)
                if path.is_symlink() or path.stat().st_uid != os.getuid():
                    raise LaunchError(f"Expected a project directory owned by this account: {path}")
                path.chmod(0o700)
            self.env["DSP_WORKSPACE"] = str(data)
            policy = yaml.safe_load((ROOT / "policies/runtime.yaml").read_text())
            policy["container_name_prefix"] = self.runtime_prefix
            policy["container_config"]["network_mode"] = self.env["DSP_NETWORK_NAME"]
            policy["runtime"]["bind_roots"] = [str(data), *(str(path) for path in roots)]
        else:
            policy = self.workload_policy(data)
        policy_text = yaml.safe_dump(policy, sort_keys=False)
        self.env["DSP_POLICY_DIGEST"] = hashlib.sha256(policy_text.encode()).hexdigest()
        self.write_policy(policy_text)

    @staticmethod
    def workload_policy(data):
        policy = yaml.safe_load((ROOT / "policies/workload.yaml").read_text())
        mounts = [
            mount
            for mount in policy["volumes"]
            if mount["container_path"] == WORKLOAD_TARGET
        ]
        if len(mounts) != 1 or mounts[0]["read_write"] is not True:
            raise LaunchError(
                f"The workload policy must have one read-write bind to {WORKLOAD_TARGET}."
            )
        mounts[0]["host_path"] = str(data)
        return policy

    def write_policy(self, policy_text):
        # The private project directory contains both the socket lock and policy.
        # Docker's proxy uses the mapped primary group for its writable mounts.
        try:
            for path in (self.socket_dir, self.log_dir, self.policy_dir):
                path.mkdir(mode=0o700, exist_ok=True)
                if path.is_symlink() or path.stat().st_uid != os.getuid():
                    raise LaunchError(
                        f"Expected a project storage directory owned by this account: {path}"
                    )
                if path != self.policy_dir and self.engine_name == "docker":
                    os.chown(path, -1, os.getegid())
                    path.chmod(0o770)
                else:
                    path.chmod(0o700)

            with tempfile.NamedTemporaryFile(
                mode="w", dir=self.policy_dir, delete=False
            ) as generated:
                pending = Path(generated.name)
                try:
                    generated.write(policy_text)
                    generated.flush()
                    # Docker maps the policy file's host owner to container root.
                    pending.chmod(0o644)
                    pending.replace(self.policy_dir / "workload.yaml")
                finally:
                    pending.unlink(missing_ok=True)
            if self.engine_name == "docker":
                self.policy_dir.chmod(0o755)
        except OSError as error:
            raise LaunchError(
                f"Cannot prepare project storage at {self.storage}: {error}"
            ) from error

    def service_id(self, service):
        return self.run(
            *self.engine,
            "ps",
            "-aq",
            "--no-trunc",
            "--filter",
            f"label=com.docker.compose.project={self.name}",
            "--filter",
            f"label=com.docker.compose.service={service}",
        ).stdout.strip()

    def wait_for_proxy(self):
        deadline = time.monotonic() + 30
        parent = self.service_id("parent")
        while parent:
            result = self.run(
                *self.engine,
                "exec",
                parent,
                "docker",
                "version",
                "--format",
                "{{.Server.APIVersion}}",
                timeout=10,
                check=False,
            )
            if result.returncode == 0:
                return result.stdout.strip()
            if time.monotonic() >= deadline:
                break
            time.sleep(1)
        logs = self.run(
            *self.compose, "logs", "--tail", "30", "docker-socket-policy", check=False
        )
        hint = (
            " Use rootless Podman if Docker cannot provide the required access."
            if self.engine_name == "docker"
            else ""
        )
        raise LaunchError(
            f"The policy proxy did not become ready. Check engine socket {self.socket} "
            f"and project storage {self.storage}.{hint}\n{logs.stdout}{logs.stderr}".strip()
        )

    def start(self):
        self.run(*self.compose, "config", "--quiet")
        if self.canvas:
            for service, image in (
                ("docker-socket-policy", self.env.get("DSP_PROXY_IMAGE", "localhost/openhands-sandbox-proxy:dev")),
                ("parent", self.env.get("DSP_CANVAS_IMAGE", "localhost/openhands-sandbox-canvas:dev")),
            ):
                if self.run(*self.engine, "image", "inspect", image, check=False).returncode:
                    self.run(*self.compose, "build", service, timeout=1200)
            if self.run(*self.engine, "image", "inspect", RUNTIME_IMAGE, check=False).returncode:
                self.run(*self.engine, "pull", RUNTIME_IMAGE, timeout=600)
        self.run(*self.compose, "up", "-d", timeout=240)
        api_version = self.wait_for_proxy()
        if self.canvas:
            self.wait_for_canvas()
        return api_version

    def down(self):
        if self.service_id("parent"):
            self.run(*self.compose, "stop", "parent", timeout=90)
        if self.canvas:
            runtimes = self.run(
                *self.engine, "ps", "-aq", "--no-trunc",
                "--filter", f"name=^{self.runtime_prefix}",
                "--filter", f"network={self.env['DSP_NETWORK_NAME']}",
            ).stdout.split()
            for runtime in runtimes:
                self.run(*self.engine, "rm", "-f", "--ignore", runtime)
        self.run(*self.compose, "down", timeout=90)

    @property
    def url(self):
        port = int(self.env.get("OPENHANDS_PORT") or "3000")
        if not 1 <= port <= 65535:
            raise LaunchError("OPENHANDS_PORT must be between 1 and 65535.")
        return f"http://127.0.0.1:{port}"

    def wait_for_canvas(self):
        deadline = time.monotonic() + 120
        opener = build_opener(ProxyHandler({}))
        for route in ("/ready", "/canvas/"):
            while True:
                try:
                    with opener.open(self.url + route, timeout=2) as response:
                        if response.status == 200:
                            break
                except (OSError, URLError):
                    pass
                if time.monotonic() >= deadline:
                    raise LaunchError(f"Agent Canvas did not become ready at {self.url + route}. Run openhands-sandbox logs.")
                time.sleep(1)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("up", "down", "status", "logs"), nargs="?", default="up")
    parser.add_argument("--engine", choices=("podman", "docker"), default="podman")
    parser.add_argument("--engine-socket", type=Path)
    parser.add_argument("--workload-data", type=Path, default=Path.home() / "openhands-workspace")
    parser.add_argument("--project-name", default="openhands-sandbox")
    state_home = Path(os.environ.get("XDG_STATE_HOME", Path.home() / ".local/state"))
    parser.add_argument(
        "--state-dir", type=Path, default=state_home / "openhands-sandbox"
    )
    args = parser.parse_args()
    if args.engine != "podman":
        parser.error("Agent Canvas requires rootless Podman")
    allowed = "abcdefghijklmnopqrstuvwxyz0123456789"
    if (
        not args.project_name
        or args.project_name[0] not in allowed
        or set(args.project_name) - set(allowed + "-_")
    ):
        parser.error(
            "--project-name must start with a lowercase letter or digit "
            "and use only lowercase letters, digits, hyphens, and underscores"
        )

    try:
        project = Project(
            args.engine, args.engine_socket, args.state_dir, args.project_name
        )
        project.preflight(starting=args.action == "up")
        with project.locked_storage():
            if args.action == "up":
                url = project.url
                project.prepare(args.workload_data)
                project.start()
                print(f"Agent Canvas is ready at {url}/canvas/")
            elif args.action == "down":
                project.down()
            else:
                result = project.run(*project.compose, "ps" if args.action == "status" else "logs")
                print(result.stdout, end="")
                print(result.stderr, end="", file=sys.stderr)
    except (
        LaunchError,
        OSError,
        ValueError,
        subprocess.TimeoutExpired,
        yaml.YAMLError,
    ) as error:
        print(error, file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())

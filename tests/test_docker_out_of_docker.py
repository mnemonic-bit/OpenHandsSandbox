"""Exercise the workload policy through the parent on a disposable Compose project."""

import json
import os
import shlex
import socket
import subprocess
import sys
import time
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory, TemporaryFile
from unittest.mock import patch
from uuid import uuid4

ROOT = Path(__file__).resolve().parents[1]
HOST_SOCKET = Path("/var/run/docker.sock")
PROXY_DIRECTORY = "/run/docker-socket-policy"
PROXY_SOCKET = f"{PROXY_DIRECTORY}/docker-socket-policy.sock"
PROJECTS = Path("/mnt/data/projects")
ALPINE = "alpine:3.21"
BUSYBOX = "busybox:1.37"
DOCKER = ("docker", "--host", f"unix://{HOST_SOCKET}")
TEST_LABEL = "workload-policy-test"


def run(*command, timeout=30, check=True, env=None):
    result = subprocess.run(
        command, cwd=ROOT, env=env, capture_output=True, timeout=timeout, check=False
    )
    if check and result.returncode:
        stderr = result.stderr.decode(errors="replace").strip()
        stdout = result.stdout.decode(errors="replace").strip()
        raise AssertionError(
            f"{shlex.join(command)} exited {result.returncode}\n{stderr}\n{stdout}"
        )
    return result


def output(result):
    return result.stdout.decode().strip()


class DockerOutOfDockerTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.project = f"workload-test-{uuid4().hex[:12]}"
        cls.label = f"{TEST_LABEL}={cls.project}"
        cls.rootless = os.environ.get("TEST_ROOTLESS_ENGINE")
        cls.env = None
        cls.host_socket = HOST_SOCKET
        cls.projects = PROJECTS
        cls.engine = DOCKER
        cls.compose = (
            *DOCKER,
            "compose",
            "-f",
            str(ROOT / "tests/policy-compose.yml"),
            "-p",
            cls.project,
        )

        if cls.rootless:
            from launch import Project

            if cls.rootless not in ("podman", "docker"):
                raise RuntimeError("TEST_ROOTLESS_ENGINE must be podman or docker")
            temporary = TemporaryDirectory(prefix="workload-test-")
            cls.addClassCleanup(temporary.cleanup)
            directory = Path(temporary.name).resolve()
            cls.projects = directory / "data"
            cls.projects.mkdir()
            socket = os.environ.get("TEST_ENGINE_SOCKET")
            project = Project(
                cls.rootless,
                Path(socket) if socket else None,
                directory / "state",
                cls.project,
                canvas=False,
            )
            project.preflight()
            cls.rootless_project = project
            cls.host_socket = project.socket
            cls.socket_directory = project.socket_dir
            cls.log_directory = project.log_dir
            cls.engine = project.engine
            cls.compose = project.compose
            cls.env = project.env
        else:
            if not HOST_SOCKET.is_socket():
                raise RuntimeError(f"Docker Engine must be available at {HOST_SOCKET}")
            if not PROJECTS.is_dir():
                raise RuntimeError(
                    f"Create {PROJECTS} on the Docker host before running this suite"
                )
            cls.run_command(*cls.compose, "config", "--quiet")

        cls.addClassCleanup(
            cls.run_command, *cls.compose, "down", "--volumes", timeout=90
        )
        cls.addClassCleanup(cls.remove_workloads)
        if cls.rootless:
            with project.locked_storage():
                project.prepare(cls.projects)
                cls.api_version = project.start()
        else:
            cls.run_command(*cls.compose, "up", "-d", timeout=240)
            cls.wait_for_proxy()
        # Seed the workload image so a pull-policy failure cannot mask other failures.
        cls.run_command(*cls.engine, "pull", ALPINE, timeout=180)

    @classmethod
    def run_command(cls, *command, **kwargs):
        return run(*command, env=cls.env, **kwargs)

    @classmethod
    def inspect(cls, container):
        return json.loads(
            output(cls.run_command(*cls.engine, "container", "inspect", container))
        )[0]

    @classmethod
    def service_id(cls, service):
        if cls.rootless:
            return cls.rootless_project.service_id(service)
        return output(cls.run_command(*cls.compose, "ps", "-q", service))

    @classmethod
    def wait_for_proxy(cls):
        deadline = time.monotonic() + 30
        while True:
            version = cls.parent_docker(
                "version", "--format", "{{.Server.APIVersion}}", check=False
            )
            if version.returncode == 0:
                cls.api_version = output(version)
                break
            if time.monotonic() >= deadline:
                logs = cls.run_command(
                    *cls.compose,
                    "logs",
                    "--tail",
                    "30",
                    "docker-socket-policy",
                    check=False,
                )
                raise AssertionError(
                    "Proxy never became ready.\n"
                    f"{version.stderr.decode(errors='replace')}\n"
                    f"{(logs.stdout + logs.stderr).decode(errors='replace')}"
                )
            time.sleep(1)

    @classmethod
    def parent_docker(cls, *args, **kwargs):
        return cls.run_command(
            *cls.engine, "exec", cls.service_id("parent"), "docker", *args, **kwargs
        )

    @classmethod
    def remove_workloads(cls):
        containers = output(
            cls.run_command(*cls.engine, "ps", "-aq", "--filter", f"label={cls.label}")
        )
        if containers:
            cls.run_command(*cls.engine, "rm", "-f", *containers.splitlines())

    def create_workload(self, *options):
        result = self.parent_docker("create", "--label", self.label, *options)
        return output(result)

    def proxy_post(self, path, body):
        payload = json.dumps(body).encode()
        request = (
            f"POST /v{self.api_version}{path} HTTP/1.1\r\n"
            "Host: docker\r\nConnection: close\r\nContent-Type: application/json\r\n"
            f"Content-Length: {len(payload)}\r\n\r\n"
        ).encode() + payload
        # Keep stdin open until the proxy closes its side of the HTTP connection.
        command = (
            *self.engine,
            "exec",
            "-i",
            self.service_id("parent"),
            "docker",
            "system",
            "dial-stdio",
        )
        with TemporaryFile() as stdout, TemporaryFile() as stderr:
            with subprocess.Popen(
                command,
                cwd=ROOT,
                env=self.env,
                stdin=subprocess.PIPE,
                stdout=stdout,
                stderr=stderr,
            ) as process:
                try:
                    process.stdin.write(request)
                    process.stdin.flush()
                    returncode = process.wait(timeout=30)
                finally:
                    if process.poll() is None:
                        process.kill()
            stderr.seek(0)
            self.assertEqual(returncode, 0, stderr.read().decode(errors="replace"))
            stdout.seek(0)
            response = stdout.read()
        status_line = response.split(b"\r\n", 1)[0].split()
        self.assertTrue(status_line and status_line[0].startswith(b"HTTP/"), response)
        self.assertGreaterEqual(len(status_line), 2, response)
        return int(status_line[1]), response.decode(errors="replace")

    def test_parent_uses_only_the_proxy_socket(self):
        parent_id = self.service_id("parent")
        parent = self.inspect(parent_id)
        proxy = self.inspect(self.service_id("docker-socket-policy"))
        self.assertIn(f"DOCKER_HOST=unix://{PROXY_SOCKET}", parent["Config"]["Env"])
        self.assertEqual(len(parent["Mounts"]), 1)
        shared_mount = parent["Mounts"][0]
        self.assertEqual(shared_mount["Destination"], PROXY_DIRECTORY)
        proxy_mounts = {mount["Destination"]: mount for mount in proxy["Mounts"]}
        self.assertEqual(
            proxy_mounts[PROXY_DIRECTORY]["Source"], shared_mount["Source"]
        )
        self.assertEqual(proxy_mounts[str(HOST_SOCKET)]["Type"], "bind")
        self.assertEqual(
            Path(proxy_mounts[str(HOST_SOCKET)]["Source"]).resolve(),
            self.host_socket.resolve(),
        )
        if self.rootless:
            self.assertEqual(shared_mount["Type"], "bind")
            self.assertEqual(Path(shared_mount["Source"]), self.socket_directory)
            self.assertEqual(
                Path(proxy_mounts["/var/log/docker-socket-policy"]["Source"]),
                self.log_directory,
            )
            self.assertEqual(proxy["Config"]["User"], "65532:65532")
            for service in (parent, proxy):
                self.assertFalse(service["HostConfig"]["Privileged"])
            self.assertTrue(
                (self.socket_directory / "docker-socket-policy.sock.lock").is_file()
            )
            self.assertTrue((self.log_directory / "audit.log").is_file())
        else:
            self.assertEqual(shared_mount["Type"], "volume")
        self.run_command(*self.engine, "exec", parent_id, "test", "-S", PROXY_SOCKET)
        self.run_command(
            *self.engine, "exec", parent_id, "test", "!", "-S", str(HOST_SOCKET)
        )

    def test_allowed_images_can_be_pulled(self):
        for image in (ALPINE, BUSYBOX):
            with self.subTest(image=image):
                self.parent_docker("pull", image, timeout=180)
                self.run_command(*self.engine, "image", "inspect", image)

    def test_allowed_workload_runs_on_the_host_daemon(self):
        for bind in (
            ("-v", f"{self.projects}:{PROJECTS}"),
            ("--mount", f'type=bind,"source={self.projects}",target={PROJECTS}'),
        ):
            with self.subTest(bind=bind):
                filename = f".{self.project}-{uuid4().hex}"
                marker = self.projects / filename
                command = ("test", "-d", str(PROJECTS))
                if self.rootless:
                    command = (
                        "sh",
                        "-c",
                        'printf "%s" "workload wrote this" > "$1"',
                        "sh",
                        str(PROJECTS / filename),
                    )
                try:
                    workload = self.create_workload(
                        "--name",
                        "workload",
                        *bind,
                        ALPINE,
                        *command,
                    )
                    try:
                        container = self.inspect(workload)
                        self.assertEqual(container["Id"], workload)
                        mount = next(
                            (
                                mount
                                for mount in container["Mounts"]
                                if mount["Destination"] == str(PROJECTS)
                            ),
                            None,
                        )
                        self.assertIsNotNone(mount)
                        self.assertEqual(
                            (mount["Type"], mount["Source"], mount["RW"]),
                            ("bind", str(self.projects), True),
                        )
                        self.parent_docker("start", workload)
                        self.assertEqual(
                            output(self.parent_docker("wait", workload)), "0"
                        )
                        self.assertEqual(
                            self.inspect(workload)["State"]["Status"], "exited"
                        )
                        if self.rootless:
                            self.assertEqual(marker.read_text(), "workload wrote this")
                    finally:
                        self.run_command(*self.engine, "rm", "-f", workload)
                finally:
                    if self.rootless:
                        marker.unlink(missing_ok=True)

    def test_policy_denies_disallowed_container_creation(self):
        cases = (
            ("image outside allowlist", {"Image": "hello-world:latest"}),
            ("unapproved legacy bind", {"HostConfig": {"Binds": ["/tmp:/probe:ro"]}}),
            (
                "unapproved structured bind",
                {
                    "HostConfig": {
                        "Mounts": [
                            {
                                "Type": "bind",
                                "Source": "/tmp",
                                "Target": "/probe",
                                "ReadOnly": True,
                            }
                        ]
                    }
                },
            ),
            ("SYS_ADMIN", {"HostConfig": {"CapAdd": ["SYS_ADMIN"]}}),
            ("host PID namespace", {"HostConfig": {"PidMode": "host"}}),
        )
        for case, overrides in cases:
            with self.subTest(case=case):
                status, response = self.proxy_post(
                    "/containers/create",
                    {
                        "Image": ALPINE,
                        "Cmd": ["true"],
                        "Labels": {TEST_LABEL: self.project},
                        **overrides,
                    },
                )
                self.assertEqual(status, 403, response)

    def test_privileged_request_is_normalized_and_exec_is_denied(self):
        workload = self.create_workload("--privileged", ALPINE, "true")
        config = self.inspect(workload)["HostConfig"]
        self.assertFalse(config["Privileged"])
        self.assertTrue(
            {"no-new-privileges", "no-new-privileges:true"} & set(config["SecurityOpt"])
        )
        status, response = self.proxy_post(
            f"/containers/{workload}/exec", {"Cmd": ["true"]}
        )
        self.assertEqual(status, 403, response)

    @unittest.skipUnless(
        os.environ.get("TEST_ROOTLESS_ENGINE"), "rootless launcher only"
    )
    def test_rootless_preflight_diagnostics(self):
        from launch import LaunchError, Project

        with TemporaryDirectory() as temporary:
            directory = Path(temporary)
            engine_socket = directory / "engine.sock"
            command = (
                sys.executable,
                str(ROOT / "launch.py"),
                "up",
                "--engine-socket",
                str(engine_socket),
                "--workload-data",
                str(self.projects),
                "--state-dir",
                str(directory / "state"),
            )
            if self.rootless == "docker":
                command += ("--engine", "docker")
            missing = self.run_command(*command, check=False)
            self.assertNotEqual(missing.returncode, 0)
            self.assertIn(
                f"Missing {self.rootless} engine socket", missing.stderr.decode()
            )
            self.assertFalse((directory / "state").exists())

            with socket.socket(socket.AF_UNIX) as server:
                server.bind(str(engine_socket))
                engine_socket.chmod(0)
                inaccessible = self.run_command(*command, check=False)
                self.assertNotEqual(inaccessible.returncode, 0)
                self.assertIn(
                    f"engine at {engine_socket.resolve()}", inaccessible.stderr.decode()
                )
                self.assertFalse((directory / "state").exists())

                engine_socket.chmod(0o600)
                docker = Project(
                    "docker", engine_socket, directory / "state", self.project
                )
                info = subprocess.CompletedProcess(
                    [], 0, '{"SecurityOptions":["name=rootless"]}', ""
                )
                diagnostic = self.assertRaisesRegex(LaunchError, "Use rootless Podman")
                with patch.object(docker, "run", return_value=info), diagnostic:
                    docker.preflight()
                self.assertEqual(engine_socket.stat().st_mode & 0o777, 0o600)

    def test_unavailable_proxy_blocks_parent_docker_access(self):
        try:
            self.run_command(*self.compose, "stop", "docker-socket-policy")
            self.run_command(*self.engine, "exec", self.service_id("parent"), "true")
            self.assertNotEqual(
                self.parent_docker("version", check=False).returncode, 0
            )
        finally:
            self.run_command(*self.compose, "start", "docker-socket-policy")
            self.wait_for_proxy()

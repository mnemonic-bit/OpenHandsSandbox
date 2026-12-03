"""Exercise the workload policy through the parent on a disposable Compose project."""

import json
from pathlib import Path
import shlex
import subprocess
from tempfile import TemporaryFile
import time
import unittest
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


def run(*command, timeout=30, check=True):
    result = subprocess.run(
        command, cwd=ROOT, capture_output=True, timeout=timeout
    )
    if check and result.returncode:
        stderr = result.stderr.decode(errors="replace").strip()
        stdout = result.stdout.decode(errors="replace").strip()
        raise AssertionError(f"{shlex.join(command)} exited {result.returncode}\n{stderr}\n{stdout}")
    return result


def output(result):
    return result.stdout.decode().strip()


def inspect(container):
    return json.loads(output(run(*DOCKER, "container", "inspect", container)))[0]


class DockerOutOfDockerTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        if not HOST_SOCKET.is_socket():
            raise RuntimeError(f"Docker Engine must be available at {HOST_SOCKET}")
        if not PROJECTS.is_dir():
            raise RuntimeError(f"Create {PROJECTS} on the Docker host before running this suite")

        cls.project = f"workload-test-{uuid4().hex[:12]}"
        cls.label = f"{TEST_LABEL}={cls.project}"
        cls.compose = (*DOCKER, "compose", "-f", str(ROOT / "docker-compose.yml"), "-p", cls.project)
        run(*cls.compose, "config", "--quiet")
        cls.addClassCleanup(run, *cls.compose, "down", "--volumes", timeout=60)
        cls.addClassCleanup(cls.remove_workloads)
        run(*cls.compose, "up", "-d", timeout=180)
        cls.wait_for_proxy()
        # Seed the workload image so a pull-policy failure cannot mask other failures.
        run(*DOCKER, "pull", ALPINE, timeout=180)

    @classmethod
    def wait_for_proxy(cls):
        deadline = time.monotonic() + 30
        while True:
            version = cls.parent_docker("version", "--format", "{{.Server.APIVersion}}", check=False)
            if version.returncode == 0:
                cls.api_version = output(version)
                break
            if time.monotonic() >= deadline:
                logs = run(*cls.compose, "logs", "--tail", "30", "docker-socket-policy", check=False)
                raise AssertionError(
                    "Proxy never became ready.\n"
                    f"{version.stderr.decode(errors='replace')}\n"
                    f"{(logs.stdout + logs.stderr).decode(errors='replace')}"
                )
            time.sleep(1)

    @classmethod
    def parent_docker(cls, *args, **kwargs):
        return run(*cls.compose, "exec", "-T", "parent", "docker", *args, **kwargs)

    @classmethod
    def remove_workloads(cls):
        containers = output(run(*DOCKER, "ps", "-aq", "--filter", f"label={cls.label}"))
        if containers:
            run(*DOCKER, "rm", "-f", *containers.splitlines())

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
        command = (*self.compose, "exec", "-T", "parent", "docker", "system", "dial-stdio")
        with TemporaryFile() as stdout, TemporaryFile() as stderr:
            with subprocess.Popen(
                command, cwd=ROOT, stdin=subprocess.PIPE, stdout=stdout, stderr=stderr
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
        parent = inspect(output(run(*self.compose, "ps", "-q", "parent")))
        proxy = inspect(output(run(*self.compose, "ps", "-q", "docker-socket-policy")))
        self.assertIn(f"DOCKER_HOST=unix://{PROXY_SOCKET}", parent["Config"]["Env"])
        self.assertEqual(len(parent["Mounts"]), 1)
        shared_mount = parent["Mounts"][0]
        self.assertEqual(shared_mount["Type"], "volume")
        self.assertEqual(shared_mount["Destination"], PROXY_DIRECTORY)
        proxy_mounts = {mount["Destination"]: mount for mount in proxy["Mounts"]}
        self.assertEqual(proxy_mounts[PROXY_DIRECTORY]["Name"], shared_mount["Name"])
        self.assertEqual(proxy_mounts[str(HOST_SOCKET)]["Type"], "bind")
        self.assertEqual(Path(proxy_mounts[str(HOST_SOCKET)]["Source"]).resolve(), HOST_SOCKET.resolve())
        run(*self.compose, "exec", "-T", "parent", "test", "-S", PROXY_SOCKET)
        run(*self.compose, "exec", "-T", "parent", "test", "!", "-S", str(HOST_SOCKET))

    def test_allowed_images_can_be_pulled(self):
        for image in (ALPINE, BUSYBOX):
            with self.subTest(image=image):
                self.parent_docker("pull", image, timeout=180)
                run(*DOCKER, "image", "inspect", image)

    def test_allowed_workload_runs_on_the_host_daemon(self):
        workload = self.create_workload(
            "--name", "workload", "-v", f"{PROJECTS}:{PROJECTS}", ALPINE, "test", "-d", str(PROJECTS)
        )
        container = inspect(workload)
        self.assertEqual(container["Id"], workload)
        mount = next((mount for mount in container["Mounts"] if mount["Destination"] == str(PROJECTS)), None)
        self.assertIsNotNone(mount)
        self.assertEqual((mount["Type"], mount["Source"], mount["RW"]), ("bind", str(PROJECTS), True))
        self.parent_docker("start", workload)
        self.assertEqual(output(self.parent_docker("wait", workload)), "0")
        self.assertEqual(inspect(workload)["State"]["Status"], "exited")

    def test_policy_denies_disallowed_container_creation(self):
        cases = (
            ("image outside allowlist", {"Image": "hello-world:latest"}),
            ("unapproved legacy bind", {"HostConfig": {"Binds": ["/tmp:/probe:ro"]}}),
            ("unapproved structured bind", {"HostConfig": {"Mounts": [
                {"Type": "bind", "Source": "/tmp", "Target": "/probe", "ReadOnly": True}
            ]}}),
            ("SYS_ADMIN", {"HostConfig": {"CapAdd": ["SYS_ADMIN"]}}),
            ("host PID namespace", {"HostConfig": {"PidMode": "host"}}),
        )
        for case, overrides in cases:
            with self.subTest(case=case):
                status, response = self.proxy_post("/containers/create", {
                    "Image": ALPINE, "Cmd": ["true"],
                    "Labels": {TEST_LABEL: self.project}, **overrides,
                })
                self.assertEqual(status, 403, response)

    def test_privileged_request_is_normalized_and_exec_is_denied(self):
        workload = self.create_workload("--privileged", ALPINE, "true")
        config = inspect(workload)["HostConfig"]
        self.assertFalse(config["Privileged"])
        self.assertIn("no-new-privileges:true", config["SecurityOpt"])
        status, response = self.proxy_post(f"/containers/{workload}/exec", {"Cmd": ["true"]})
        self.assertEqual(status, 403, response)

    def test_unavailable_proxy_blocks_parent_docker_access(self):
        try:
            run(*self.compose, "stop", "docker-socket-policy")
            run(*self.compose, "exec", "-T", "parent", "true")
            self.assertNotEqual(self.parent_docker("version", check=False).returncode, 0)
        finally:
            run(*self.compose, "start", "docker-socket-policy")
            self.wait_for_proxy()

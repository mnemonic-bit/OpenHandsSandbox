import json
import os
import socket
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from urllib.error import HTTPError
from urllib.request import ProxyHandler, Request, build_opener
from uuid import uuid4

from launch import Project


@unittest.skipUnless(os.environ.get("TEST_ROOTLESS_ENGINE") == "podman", "requires rootless Podman")
class AgentCanvasTest(unittest.TestCase):
    def test_canvas_starts_and_releases_a_conversation_runtime(self):
        with TemporaryDirectory(prefix="canvas-test-") as directory:
            root = Path(directory).resolve()
            engine_socket = os.environ.get("TEST_ENGINE_SOCKET")
            project = Project(
                "podman", Path(engine_socket) if engine_socket else None,
                root / "state", f"canvas-test-{uuid4().hex[:10]}",
            )
            with socket.socket() as listener:
                listener.bind(("127.0.0.1", 0))
                project.env["OPENHANDS_PORT"] = str(listener.getsockname()[1])
            project.preflight()
            with project.locked_storage():
                project.prepare(root / "workspace")
                try:
                    self.check_conversation(project, root / "workspace")
                finally:
                    project.down()

    def check_conversation(self, project, workspace):
        project.start()
        opener = build_opener(ProxyHandler({}))
        with opener.open(project.url + "/canvas/", timeout=10) as response:
            self.assertEqual(response.status, 200)
            self.assertEqual(response.headers.get_content_type(), "text/html")

        key = (project.app_dir / "agent-canvas/api-key.txt").read_text().strip()

        def request(method, path, payload=None):
            req = Request(
                project.url + path,
                method=method,
                data=None if payload is None else json.dumps(payload).encode(),
                headers={"X-Session-API-Key": key, "Content-Type": "application/json"},
            )
            try:
                with opener.open(req, timeout=150) as response:
                    return response.status, response.read()
            except HTTPError as error:
                self.fail(f"{method} {path}: HTTP {error.code}: {error.read().decode()}")

        def start_conversation(conversation_id):
            status, _ = request("POST", "/api/conversations", {
                "conversation_id": str(conversation_id),
                "agent": {
                    "kind": "Agent",
                    "llm": {"model": "gpt-4o", "usage_id": "sandbox-test"},
                    "tools": [],
                },
            })
            self.assertIn(status, (200, 201))
            runtime = project.run(
                *project.engine, "ps", "-q", "--filter", f"name=^{project.runtime_prefix}",
            ).stdout.strip()
            self.assertTrue(runtime)
            return runtime

        conversation_id = uuid4()
        runtime = start_conversation(conversation_id)
        self.assertTrue((workspace / conversation_id.hex).is_dir())
        inspected = json.loads(project.run(*project.engine, "inspect", runtime).stdout)[0]
        self.assertEqual(list(inspected["NetworkSettings"]["Networks"]), [project.env["DSP_NETWORK_NAME"]])
        self.assertFalse(inspected["HostConfig"]["Privileged"])
        self.assertFalse(inspected["HostConfig"]["PortBindings"])
        self.assertNotIn("/var/run/docker.sock", {mount["Destination"] for mount in inspected["Mounts"]})
        status, _ = request("DELETE", f"/api/conversations/{conversation_id}/runtime")
        self.assertEqual(status, 204)
        self.assertEqual(project.run(*project.engine, "container", "exists", runtime, check=False).returncode, 1)

        audit = [
            json.loads(line)
            for line in (project.log_dir / "audit.log").read_text().splitlines()
        ]
        allowed = [row["uri"] for row in audit if row["decision"] == "ALLOW"]
        for operation in ("create", "start", "stop"):
            self.assertTrue(
                any(f"/{operation}" in uri for uri in allowed),
                f"Missing proxied runtime {operation}",
            )

        runtime = start_conversation(uuid4())
        project.down()
        self.assertEqual(project.run(*project.engine, "container", "exists", runtime, check=False).returncode, 1)

use std::{
    env, fs,
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    os::unix::{fs::PermissionsExt, net::UnixListener},
    path::{Path, PathBuf},
    process::{Command, Output},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use rustix::{
    io::Errno,
    process::{Pid, Signal, WaitOptions, kill_process, waitpid},
};
use serde_json::{Value, json};
use tempfile::{TempDir, tempdir};
use uuid::Uuid;

use super::{
    Engine,
    project::{Project, Stack, local_http, run, run_with_input, stdout},
};

const HOST_SOCKET: &str = "/var/run/docker.sock";
const PROXY_DIR: &str = "/run/docker-socket-policy";
const PROXY_SOCKET: &str = "/run/docker-socket-policy/docker-socket-policy.sock";
const TARGET: &str = "/mnt/data/projects";
const ALPINE: &str = "alpine:3.21";
const BUSYBOX: &str = "busybox:1.37";
const LABEL: &str = "workload-policy-test";

fn test_socket() -> Option<PathBuf> {
    env::var_os("TEST_ENGINE_SOCKET").map(PathBuf::from)
}

fn unique(prefix: &str) -> String {
    format!("{prefix}-{}", &Uuid::new_v4().simple().to_string()[..12])
}

#[test]
fn docker_preflight_requires_primary_group_socket_write_access() -> Result<()> {
    let root = tempdir()?;
    let socket = root.path().join("engine.sock");
    let _listener = UnixListener::bind(&socket)?;
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))?;
    let meta = socket.metadata()?;
    let mut project = Project::new(
        Engine::Docker,
        Some(socket.clone()),
        root.path().join("state"),
        "test".into(),
        Stack::Workload,
    )?;
    let info = json!({"SecurityOptions":["name=rootless"]});
    assert!(
        project
            .check_engine_info(&info, &meta, true)
            .unwrap_err()
            .to_string()
            .contains("Use rootless Podman")
    );
    project.check_engine_info(&info, &meta, false)?;
    assert_eq!(socket.metadata()?.permissions().mode() & 0o777, 0o600);
    Ok(())
}

#[test]
fn project_storage_is_private_locked_and_policies_are_scoped() -> Result<()> {
    let root = tempdir()?;
    let state = root.path().join("state");
    let workspace = root.path().join("workspace");
    let socket = root.path().join("engine.sock");
    let mut project = Project::new(
        Engine::Podman,
        Some(socket),
        state.clone(),
        "test".into(),
        Stack::Canvas,
    )?;
    let lock = project.locked_storage()?;
    assert!(
        project
            .locked_storage()
            .unwrap_err()
            .to_string()
            .contains("Another launcher")
    );
    assert!(
        project
            .prepare(&state)
            .unwrap_err()
            .to_string()
            .contains("overlaps")
    );
    project.install_assets()?;
    project.prepare(&workspace)?;
    let file = project.storage.join("policies/workload.yaml");
    let policy: Value = serde_saphyr::from_str(&fs::read_to_string(&file)?)?;
    assert_eq!(policy["container_name_prefix"], project.runtime_prefix);
    assert_eq!(policy["container_config"]["network_mode"], project.network);
    assert_eq!(
        policy["runtime"]["bind_roots"],
        json!([
            workspace.canonicalize()?,
            project.storage.join("canvas/conversations"),
            project.storage.join("canvas/runtime-data")
        ])
    );
    assert_eq!(file.metadata()?.permissions().mode() & 0o777, 0o644);
    assert_eq!(
        project.storage.metadata()?.permissions().mode() & 0o777,
        0o700
    );
    drop(lock);
    assert!(project.locked_storage().is_ok());
    Ok(())
}

#[test]
fn canvas_replaces_cached_images_from_an_older_launcher() -> Result<()> {
    let root = tempdir()?;
    let store = root.path().join("images");
    let launches = root.path().join("launches");
    let stale = [
        "localhost/openhands-sandbox-proxy:dev",
        "localhost/openhands-sandbox-canvas:dev",
        "localhost/openhands-sandbox-runtime:1.73.1-python-devin-3000.17.20",
    ];
    fs::write(&store, format!("{}\n", stale.join("\n")))?;
    let tools = root.path().join("bin");
    fs::create_dir(&tools)?;
    for (name, script) in [
        (
            "podman",
            r#"#!/bin/sh
set -eu
case "$1 $2" in
    "image inspect") grep -Fxq "$3" "$IMAGE_STORE" ;;
    "build --tag")
        test -f "$4/Dockerfile"
        if [ -n "$FAIL_RUNTIME_BUILD" ]; then
            echo "fixture runtime build failed" >&2
            exit 1
        fi
        printf '%s\n' "$3" >> "$IMAGE_STORE"
        ;;
    *) exit 2 ;;
esac
"#,
        ),
        (
            "podman-compose",
            r#"#!/bin/sh
set -eu
shift 5
case "$1 $2" in
    "config --quiet") ;;
    "build docker-socket-policy") printf '%s\n' "$DSP_PROXY_IMAGE" >> "$IMAGE_STORE" ;;
    "build parent") printf '%s\n' "$DSP_CANVAS_IMAGE" >> "$IMAGE_STORE" ;;
    "up -d")
        for image in "$DSP_PROXY_IMAGE" "$DSP_CANVAS_IMAGE" "$DSP_RUNTIME_IMAGE"; do
            grep -Fxq "$image" "$IMAGE_STORE"
            printf '%s\n' "$image" >> "$LAUNCHES"
        done
        ;;
    *) exit 2 ;;
esac
"#,
        ),
    ] {
        let path = tools.join(name);
        fs::write(&path, script)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }

    let mut project = Project::new(
        Engine::Podman,
        Some(root.path().join("podman.sock")),
        root.path().join("state"),
        "upgrade".into(),
        Stack::Canvas,
    )?;
    project.set_env(
        "PATH",
        env::join_paths([tools, PathBuf::from("/usr/bin"), PathBuf::from("/bin")])?,
    );
    project.set_env("IMAGE_STORE", store.as_os_str());
    project.set_env("LAUNCHES", launches.as_os_str());
    project.set_env("FAIL_RUNTIME_BUILD", "");
    let _lock = project.locked_storage()?;
    project.install_assets()?;
    project.prepare(&root.path().join("workspace"))?;
    project.start_services()?;

    let launched = fs::read_to_string(&launches)?;
    let images: Vec<_> = launched.lines().collect();
    assert_eq!(images.len(), 3);
    for (image, old) in images.iter().zip(stale) {
        let (repo, tag) = image.split_once(':').context("Missing image tag")?;
        assert_eq!(repo, old.split_once(':').unwrap().0);
        let digest = tag
            .strip_prefix("sha256-")
            .context("Missing image digest")?;
        assert_eq!(digest.len(), 64);
        assert!(digest.bytes().all(|byte| byte.is_ascii_hexdigit()));
    }
    assert_eq!(images[2], project.runtime_image());
    let policy: Value = serde_saphyr::from_str(&fs::read_to_string(
        project.storage.join("policies/workload.yaml"),
    )?)?;
    assert_eq!(
        policy["image_tag_pattern"],
        format!("^{}$", images[2].split_once(':').unwrap().1)
    );
    let expected_store = format!("{}\n{launched}", stale.join("\n"));
    assert_eq!(fs::read_to_string(&store)?, expected_store);

    project.start_services()?;
    assert_eq!(fs::read_to_string(&store)?, expected_store);
    assert_eq!(fs::read_to_string(&launches)?, launched.repeat(2));

    fs::write(&store, format!("{}\n", stale.join("\n")))?;
    project.set_env("FAIL_RUNTIME_BUILD", "1");
    let error = project.start_services().unwrap_err();
    assert!(error.to_string().contains("fixture runtime build failed"));
    assert_eq!(fs::read_to_string(&launches)?, launched.repeat(2));
    Ok(())
}

#[test]
fn proxy_readiness_timeout_reports_socket_storage_and_service_logs() -> Result<()> {
    let root = tempdir()?;
    let tools = root.path().join("bin");
    fs::create_dir(&tools)?;
    for (name, script) in [
        (
            "podman",
            r#"#!/bin/sh
case "$1" in
    ps) echo fake-parent ;;
    exec)
        [ "$2 $3 $4" = "fake-parent docker version" ] || exit 2
        echo "proxy probe ran" > "$PROBE"
        exit 1
        ;;
    *) exit 2 ;;
esac
"#,
        ),
        (
            "podman-compose",
            r#"#!/bin/sh
shift 5
[ "$*" = "logs --tail 30 docker-socket-policy" ] || exit 2
echo "test proxy log"
echo "test proxy diagnostic" >&2
"#,
        ),
    ] {
        let path = tools.join(name);
        fs::write(&path, script)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    let mut project = Project::new(
        Engine::Podman,
        Some(root.path().join("podman.sock")),
        root.path().join("state"),
        "unready-proxy".into(),
        Stack::Canvas,
    )?;
    let probe = root.path().join("probe");
    project.set_env("PATH", tools.as_os_str());
    project.set_env("PROBE", probe.as_os_str());
    let _lock = project.locked_storage()?;
    project.install_assets()?;

    let error = project
        .wait_for_proxy_with_timeout(Duration::ZERO)
        .unwrap_err()
        .to_string();
    assert_eq!(fs::read_to_string(probe)?.trim(), "proxy probe ran");
    assert!(error.starts_with("The policy proxy did not become ready."));
    assert!(error.contains(&format!("engine socket {}", project.socket.display())));
    assert!(error.contains(&format!("project storage {}", project.storage.display())));
    assert!(error.ends_with("test proxy log\ntest proxy diagnostic"));
    Ok(())
}

#[test]
fn canvas_readiness_timeout_reports_unhealthy_route() -> Result<()> {
    let root = tempdir()?;
    let mut project = Project::new(
        Engine::Podman,
        Some(root.path().join("podman.sock")),
        root.path().join("state"),
        "unready-canvas".into(),
        Stack::Canvas,
    )?;
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    project.set_env("OPENHANDS_PORT", listener.local_addr()?.port().to_string());
    let server = thread::spawn(move || -> std::io::Result<Vec<String>> {
        let mut requests = Vec::new();
        for status in ["200 OK", "503 Service Unavailable"] {
            let (mut stream, _) = listener.accept()?;
            stream.set_read_timeout(Some(Duration::from_secs(2)))?;
            let mut request = String::new();
            let mut reader = BufReader::new(&stream);
            reader.read_line(&mut request)?;
            requests.push(request.trim_end().to_owned());
            loop {
                let mut header = String::new();
                if reader.read_line(&mut header)? == 0 || header == "\r\n" {
                    break;
                }
            }
            write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )?;
        }
        Ok(requests)
    });

    let error = project.wait_for_canvas(Duration::ZERO).unwrap_err();
    assert_eq!(
        error.to_string(),
        format!(
            "Agent Canvas did not become ready at {}/canvas/. Run openhands-sandbox logs.",
            project.url()?
        )
    );
    assert_eq!(
        server.join().expect("readiness server panicked")?,
        ["GET /ready HTTP/1.1", "GET /canvas/ HTTP/1.1"]
    );
    Ok(())
}

#[test]
fn command_timeout_kills_and_reaps_child() -> Result<()> {
    let root = tempdir()?;
    let pid_file = root.path().join("child-pid");
    let error = run_with_input(
        Command::new("/bin/sh")
            .args([
                "-c",
                r#"IFS= read -r line && [ "$line" = "ready" ] || exit 2
printf '%s\n' "$$" > "$1"
exec /bin/sleep 60"#,
                "timeout-child",
            ])
            .arg(&pid_file),
        1,
        true,
        Some(b"ready\n"),
    )
    .unwrap_err();

    let pid = Pid::from_raw(fs::read_to_string(pid_file)?.trim().parse()?)
        .context("missing child PID")?;
    let child_status = waitpid(Some(pid), WaitOptions::NOHANG);
    if matches!(child_status, Ok(None)) {
        kill_process(pid, Signal::KILL)?;
        waitpid(Some(pid), WaitOptions::empty())?;
    }
    assert!(
        matches!(child_status, Err(Errno::CHILD)),
        "{child_status:?}"
    );
    assert!(error.to_string().ends_with("timed out after 1 seconds"));
    Ok(())
}

#[test]
#[ignore = "requires a rootless Podman API service"]
fn rootless_preflight_diagnostics() -> Result<()> {
    let root = tempdir()?;
    let socket = root.path().join("engine.sock");
    let state = root.path().join("state");
    let mut project = Project::new(
        Engine::Podman,
        Some(socket.clone()),
        state.clone(),
        "test".into(),
        Stack::Canvas,
    )?;
    let missing = project.preflight(true).unwrap_err().to_string();
    assert!(
        missing.contains("Missing podman engine socket"),
        "{missing}"
    );
    assert!(!state.exists());

    let _listener = UnixListener::bind(&socket)?;
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o000))?;
    let inaccessible = project.preflight(true).unwrap_err().to_string();
    assert!(
        inaccessible.contains(&format!("engine at {}", socket.canonicalize()?.display())),
        "{inaccessible}"
    );
    assert!(!state.exists());
    Ok(())
}

struct Canvas(Project);

impl Drop for Canvas {
    fn drop(&mut self) {
        if let Err(error) = self.0.down() {
            eprintln!("Could not remove Canvas test project: {error:#}");
        }
    }
}

#[test]
#[ignore = "requires rootless Podman with Netavark, Podman Compose and image registries"]
fn canvas_starts_and_releases_a_conversation_runtime() -> Result<()> {
    let root = tempdir()?;
    let workspace = root.path().canonicalize()?.join("workspace");
    let mut project = Project::new(
        Engine::Podman,
        test_socket(),
        root.path().join("state"),
        unique("canvas-test"),
        Stack::Canvas,
    )?;
    let port = TcpListener::bind(("127.0.0.1", 0))?.local_addr()?.port();
    project.set_env("OPENHANDS_PORT", port.to_string());
    project.preflight(true)?;
    let _lock = project.locked_storage()?;
    project.install_assets()?;
    project.prepare(&workspace)?;
    let cleanup = Canvas(project);
    let project = &cleanup.0;
    project.start()?;
    let base = project.url()?;
    let response = local_http(10).get(format!("{base}/canvas/")).call()?;
    assert_eq!(response.status(), 200);
    assert_eq!(
        response
            .headers()
            .get("content-type")
            .unwrap()
            .to_str()?
            .split(';')
            .next(),
        Some("text/html")
    );

    let key = fs::read_to_string(project.storage.join("canvas/agent-canvas/api-key.txt"))?;
    let agent = local_http(150);
    let start_conversation = |conversation: Uuid| -> Result<String> {
        let response = agent.post(format!("{base}/api/conversations"))
            .header("X-Session-API-Key", key.trim()).content_type("application/json")
            .send(json!({
                "conversation_id": conversation.to_string(),
                "agent": {"kind": "Agent", "llm": {"model": "gpt-4o", "usage_id": "sandbox-test"}, "tools": []},
            }).to_string())?;
        assert!(matches!(response.status().as_u16(), 200 | 201));
        let ids = project.run(
            &[
                "ps",
                "-q",
                "--filter",
                &format!("name=^{}", project.runtime_prefix),
            ],
            30,
            true,
        )?;
        let runtime = stdout(&ids).trim().to_string();
        assert!(!runtime.is_empty());
        Ok(runtime)
    };

    let conversation = Uuid::new_v4();
    let runtime = start_conversation(conversation)?;
    assert!(workspace.join(conversation.simple().to_string()).is_dir());
    let inspected = inspect_output(&project.run(&["inspect", &runtime], 30, true)?)?;
    assert_eq!(inspected["Config"]["Image"], project.runtime_image());
    let devin = project.run(&["exec", &runtime, "devin", "acp", "--help"], 30, true)?;
    assert!(stdout(&devin).contains("Usage: devin acp"));
    let networks = inspected["NetworkSettings"]["Networks"]
        .as_object()
        .unwrap();
    assert_eq!(networks.keys().collect::<Vec<_>>(), vec![&project.network]);
    assert_eq!(inspected["HostConfig"]["Privileged"], false);
    let ports = &inspected["HostConfig"]["PortBindings"];
    assert!(ports.is_null() || ports.as_object().is_some_and(|ports| ports.is_empty()));
    assert!(
        !inspected["Mounts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|mount| mount["Destination"] == HOST_SOCKET)
    );
    let response = agent
        .delete(format!("{base}/api/conversations/{conversation}/runtime"))
        .header("X-Session-API-Key", key.trim())
        .call()?;
    assert_eq!(response.status(), 204);
    assert_eq!(
        project
            .run(&["container", "exists", &runtime], 30, false)?
            .status
            .code(),
        Some(1)
    );

    let audit = fs::read_to_string(project.storage.join("logs/audit.log"))?;
    let audit = audit
        .lines()
        .map(serde_json::from_str)
        .collect::<std::result::Result<Vec<Value>, _>>()?;
    for operation in ["create", "start", "stop"] {
        assert!(
            audit.iter().any(|row| row["decision"] == "ALLOW"
                && row["uri"]
                    .as_str()
                    .is_some_and(|uri| uri.contains(&format!("/{operation}")))),
            "Missing proxied runtime {operation}"
        );
    }
    let runtime = start_conversation(Uuid::new_v4())?;
    project.down()?;
    assert_eq!(
        project
            .run(&["container", "exists", &runtime], 30, false)?
            .status
            .code(),
        Some(1)
    );
    Ok(())
}

fn inspect_output(output: &Output) -> Result<Value> {
    let items: Vec<Value> = serde_json::from_slice(&output.stdout)?;
    items.into_iter().next().context("No inspected container")
}

struct Workload {
    project: Option<Project>,
    name: String,
    data: PathBuf,
    api: String,
    _root: TempDir,
}

impl Workload {
    fn setup() -> Result<Self> {
        let root = tempdir()?;
        let name = unique("workload-test");
        let (project, data) = match env::var("TEST_ROOTLESS_ENGINE").as_deref() {
            Ok(engine @ ("podman" | "docker")) => {
                let engine = if engine == "podman" {
                    Engine::Podman
                } else {
                    Engine::Docker
                };
                let data = root.path().canonicalize()?.join("data");
                fs::create_dir(&data)?;
                let mut project = Project::new(
                    engine,
                    test_socket(),
                    root.path().join("state"),
                    name.clone(),
                    Stack::Workload,
                )?;
                project.preflight(true)?;
                (Some(project), data)
            }
            Err(env::VarError::NotPresent) => (None, TARGET.into()),
            _ => bail!("TEST_ROOTLESS_ENGINE must be podman or docker"),
        };
        let mut fixture = Self {
            project,
            name,
            data,
            api: String::new(),
            _root: root,
        };
        fixture.api = if let Some(project) = fixture.project.as_mut() {
            let _lock = project.locked_storage()?;
            project.install_assets()?;
            project.prepare(&fixture.data)?;
            project.start()?
        } else {
            assert!(
                fixture.data.is_dir(),
                "Create {TARGET} on the Docker host before running this suite"
            );
            fixture.compose(&["config", "--quiet"], 30)?;
            fixture.compose(&["up", "-d"], 240)?;
            fixture.wait_for_proxy()?
        };
        fixture.engine(&["pull", ALPINE], 180, true)?;
        Ok(fixture)
    }

    fn engine_command(&self) -> Command {
        match &self.project {
            Some(project) => project.command(project.engine.name()),
            None => {
                let mut engine = Command::new("docker");
                engine.args(["--host", "unix:///var/run/docker.sock"]);
                engine
            }
        }
    }

    fn engine(&self, args: &[&str], timeout: u64, check: bool) -> Result<Output> {
        run(self.engine_command().args(args), timeout, check)
    }

    fn compose(&self, args: &[&str], timeout: u64) -> Result<Output> {
        if let Some(project) = &self.project {
            return project.compose(args, timeout, true);
        }
        run(
            self.engine_command()
                .arg("compose")
                .arg("-f")
                .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/policy-compose.yml"))
                .args(["-p", &self.name])
                .args(args),
            timeout,
            true,
        )
    }

    fn service_id(&self, service: &str) -> Result<String> {
        if let Some(project) = &self.project {
            return project.service_id(service);
        }
        Ok(stdout(&self.compose(&["ps", "-q", service], 30)?)
            .trim()
            .into())
    }

    fn parent_docker(&self, args: &[&str], timeout: u64, check: bool) -> Result<Output> {
        let parent = self.service_id("parent")?;
        let mut command = self.engine_command();
        run(
            command.args(["exec", &parent, "docker"]).args(args),
            timeout,
            check,
        )
    }

    fn wait_for_proxy(&self) -> Result<String> {
        if let Some(project) = &self.project {
            return project.wait_for_proxy();
        }
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let version = self.parent_docker(
                &["version", "--format", "{{.Server.APIVersion}}"],
                30,
                false,
            )?;
            if version.status.success() {
                return Ok(stdout(&version).trim().into());
            }
            if Instant::now() >= deadline {
                let logs = self.compose(&["logs", "--tail", "30", "docker-socket-policy"], 30)?;
                bail!(
                    "Proxy never became ready.\n{}\n{}{}",
                    String::from_utf8_lossy(&version.stderr),
                    stdout(&logs),
                    String::from_utf8_lossy(&logs.stderr)
                );
            }
            thread::sleep(Duration::from_secs(1));
        }
    }

    fn inspect(&self, container: &str) -> Result<Value> {
        inspect_output(&self.engine(&["container", "inspect", container], 30, true)?)
    }

    fn create(&self, args: &[&str]) -> Result<String> {
        let label = format!("{LABEL}={}", self.name);
        let mut command = vec!["create", "--label", &label];
        command.extend_from_slice(args);
        Ok(stdout(&self.parent_docker(&command, 30, true)?)
            .trim()
            .into())
    }

    fn proxy_post(&self, path: &str, payload: Value) -> Result<(u16, String)> {
        let body = payload.to_string();
        let request = format!(
            "POST /v{}{path} HTTP/1.1\r\nHost: docker\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            self.api,
            body.len()
        );
        let output = run_with_input(
            self.engine_command().args([
                "exec",
                "-i",
                &self.service_id("parent")?,
                "docker",
                "system",
                "dial-stdio",
            ]),
            30,
            true,
            Some(request.as_bytes()),
        )?;
        let response = stdout(&output);
        let mut status = response
            .lines()
            .next()
            .unwrap_or_default()
            .split_whitespace();
        assert!(
            status
                .next()
                .is_some_and(|protocol| protocol.starts_with("HTTP/")),
            "{response}"
        );
        let code = status.next().context("No HTTP response code")?.parse()?;
        Ok((code, response.into_owned()))
    }
}

impl Drop for Workload {
    fn drop(&mut self) {
        let cleanup = || -> Result<()> {
            let filter = format!("label={LABEL}={}", self.name);
            let ids = self.engine(&["ps", "-aq", "--filter", &filter], 30, true)?;
            for id in stdout(&ids).split_whitespace() {
                self.engine(&["rm", "-f", id], 30, true)?;
            }
            Ok(())
        };
        if let Err(error) = cleanup() {
            eprintln!("Could not remove test workloads: {error:#}");
        }
        if let Err(error) = self.compose(&["down", "--volumes"], 90) {
            eprintln!("Could not remove workload test project: {error:#}");
        }
    }
}

#[test]
#[ignore = "requires an engine API socket, Compose and image registries"]
fn workload_policy_acceptance() -> Result<()> {
    let fixture = Workload::setup()?;
    let parent_id = fixture.service_id("parent")?;
    let parent = fixture.inspect(&parent_id)?;
    let proxy = fixture.inspect(&fixture.service_id("docker-socket-policy")?)?;
    let parent_env = parent["Config"]["Env"].as_array().unwrap();
    assert!(parent_env.contains(&json!(format!("DOCKER_HOST=unix://{PROXY_SOCKET}"))));
    let parent_mounts = parent["Mounts"].as_array().unwrap();
    assert_eq!(parent_mounts.len(), 1);
    let parent_mount = &parent_mounts[0];
    assert_eq!(parent_mount["Destination"], PROXY_DIR);
    let proxy_mounts = proxy["Mounts"].as_array().unwrap();
    let proxy_mount = |destination: &str| {
        proxy_mounts
            .iter()
            .find(|mount| mount["Destination"] == destination)
            .unwrap()
    };
    assert_eq!(proxy_mount(PROXY_DIR)["Source"], parent_mount["Source"]);
    let engine_mount = proxy_mount(HOST_SOCKET);
    assert_eq!(engine_mount["Type"], "bind");
    let engine_socket = fixture
        .project
        .as_ref()
        .map_or(Path::new(HOST_SOCKET), |project| project.socket.as_path());
    assert_eq!(
        Path::new(engine_mount["Source"].as_str().unwrap()).canonicalize()?,
        engine_socket.canonicalize()?
    );
    if let Some(project) = &fixture.project {
        assert_eq!(parent_mount["Type"], "bind");
        let socket_dir = project.storage.join("socket");
        let log_dir = project.storage.join("logs");
        assert_eq!(parent_mount["Source"], json!(socket_dir));
        assert_eq!(
            proxy_mount("/var/log/docker-socket-policy")["Source"],
            json!(log_dir)
        );
        assert_eq!(proxy["Config"]["User"], "65532:65532");
        for service in [&parent, &proxy] {
            assert_eq!(service["HostConfig"]["Privileged"], false);
        }
        assert!(socket_dir.join("docker-socket-policy.sock.lock").is_file());
        assert!(log_dir.join("audit.log").is_file());
    } else {
        assert_eq!(parent_mount["Type"], "volume");
    }
    fixture.engine(&["exec", &parent_id, "test", "-S", PROXY_SOCKET], 30, true)?;
    fixture.engine(
        &["exec", &parent_id, "test", "!", "-S", HOST_SOCKET],
        30,
        true,
    )?;

    for image in [ALPINE, BUSYBOX] {
        fixture.parent_docker(&["pull", image], 180, true)?;
        fixture.engine(&["image", "inspect", image], 30, true)?;
    }

    for (flag, bind) in [
        ("-v", format!("{}:{TARGET}", fixture.data.display())),
        (
            "--mount",
            format!(
                "type=bind,\"source={}\",target={TARGET}",
                fixture.data.display()
            ),
        ),
    ] {
        let filename = unique(&format!(".{}", fixture.name));
        let marker = fixture.data.join(&filename);
        let target_file = format!("{TARGET}/{filename}");
        let rootless = fixture.project.is_some();
        let mut command = vec!["--name", "workload", flag, &bind, ALPINE];
        if rootless {
            command.extend([
                "sh",
                "-c",
                "printf '%s' 'workload wrote this' > \"$1\"",
                "sh",
                &target_file,
            ]);
        } else {
            command.extend(["test", "-d", TARGET]);
        }
        let workload = fixture.create(&command)?;
        let container = fixture.inspect(&workload)?;
        assert_eq!(container["Id"], workload);
        let mount = container["Mounts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|mount| mount["Destination"] == TARGET)
            .unwrap();
        assert_eq!(mount["Type"], "bind");
        assert_eq!(mount["Source"], json!(fixture.data));
        assert_eq!(mount["RW"], true);
        fixture.parent_docker(&["start", &workload], 30, true)?;
        assert_eq!(
            stdout(&fixture.parent_docker(&["wait", &workload], 30, true)?).trim(),
            "0"
        );
        assert_eq!(fixture.inspect(&workload)?["State"]["Status"], "exited");
        if rootless {
            assert_eq!(fs::read_to_string(&marker)?, "workload wrote this");
            fs::remove_file(marker)?;
        }
        fixture.engine(&["rm", "-f", &workload], 30, true)?;
    }

    for (case, overrides) in [
        (
            "image outside allowlist",
            json!({"Image":"hello-world:latest"}),
        ),
        (
            "unapproved legacy bind",
            json!({"HostConfig":{"Binds":["/tmp:/probe:ro"]}}),
        ),
        (
            "unapproved structured bind",
            json!({"HostConfig":{"Mounts":[{"Type":"bind","Source":"/tmp","Target":"/probe","ReadOnly":true}]}}),
        ),
        ("SYS_ADMIN", json!({"HostConfig":{"CapAdd":["SYS_ADMIN"]}})),
        (
            "host PID namespace",
            json!({"HostConfig":{"PidMode":"host"}}),
        ),
    ] {
        let mut body = json!({"Image":ALPINE,"Cmd":["true"],"Labels":{(LABEL):fixture.name}});
        body.as_object_mut()
            .unwrap()
            .extend(overrides.as_object().unwrap().clone());
        let (status, response) = fixture.proxy_post("/containers/create", body)?;
        assert_eq!(status, 403, "{case}: {response}");
    }

    let workload = fixture.create(&["--privileged", ALPINE, "true"])?;
    let config = fixture.inspect(&workload)?["HostConfig"].clone();
    assert_eq!(config["Privileged"], false);
    assert!(
        config["SecurityOpt"]
            .as_array()
            .unwrap()
            .iter()
            .any(|opt| opt == "no-new-privileges" || opt == "no-new-privileges:true")
    );
    let (status, response) = fixture.proxy_post(
        &format!("/containers/{workload}/exec"),
        json!({"Cmd":["true"]}),
    )?;
    assert_eq!(status, 403, "{response}");

    fixture.compose(&["stop", "docker-socket-policy"], 30)?;
    fixture.engine(&["exec", &fixture.service_id("parent")?, "true"], 30, true)?;
    assert!(
        !fixture
            .parent_docker(&["version"], 30, false)?
            .status
            .success()
    );
    fixture.compose(&["start", "docker-socket-policy"], 30)?;
    fixture.wait_for_proxy()?;
    Ok(())
}

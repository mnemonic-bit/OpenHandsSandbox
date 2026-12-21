use std::{
    env,
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::{Read, Seek, Write},
    os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use rustix::{
    fs::{self as unix, Access},
    process::{getegid, getuid},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use wait_timeout::ChildExt;

use crate::{
    Engine,
    storage::{self, atomic_write, mkdir_private, owned_dir, resolve},
};

const WORKLOAD_TARGET: &str = "/mnt/data/projects";
const IMAGE_REPOSITORY_PREFIX: &str = "localhost/openhands-sandbox-";

struct Images {
    proxy: String,
    canvas: String,
    runtime_tag: String,
}

impl Images {
    fn bundled() -> Self {
        Self {
            proxy: format!("{IMAGE_REPOSITORY_PREFIX}proxy:{}", image_tag("proxy")),
            canvas: format!("{IMAGE_REPOSITORY_PREFIX}canvas:{}", image_tag("canvas")),
            runtime_tag: image_tag("runtime"),
        }
    }

    fn runtime(&self) -> String {
        format!("{IMAGE_REPOSITORY_PREFIX}runtime:{}", self.runtime_tag)
    }
}

impl Engine {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Podman => "podman",
            Self::Docker => "docker",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stack {
    Canvas,
    #[cfg_attr(not(test), allow(dead_code))]
    Workload,
}

pub(crate) struct Project {
    pub(crate) engine: Engine,
    pub(crate) socket: PathBuf,
    pub(crate) storage: PathBuf,
    pub(crate) runtime_prefix: String,
    pub(crate) network: String,
    images: Images,
    env: Vec<(&'static str, OsString)>,
    stack: Stack,
    state_dir: PathBuf,
    name: String,
}

impl Project {
    pub(crate) fn new(
        engine: Engine,
        socket: Option<PathBuf>,
        state_dir: PathBuf,
        name: String,
        stack: Stack,
    ) -> Result<Self> {
        let socket = resolve(
            &socket.unwrap_or_else(|| {
                let runtime_dir = env::var_os("XDG_RUNTIME_DIR")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| PathBuf::from(format!("/run/user/{}", getuid().as_raw())));
                runtime_dir.join(match engine {
                    Engine::Podman => "podman/podman.sock",
                    Engine::Docker => "docker.sock",
                })
            }),
            false,
        )?;
        let state_dir = resolve(&state_dir, false)?;
        let storage = state_dir.join(engine.name()).join(&name);
        let project_key = digest(format!(
            "{}:{}",
            socket.to_str().context("Engine socket path is not UTF-8")?,
            storage
                .to_str()
                .context("Project storage path is not UTF-8")?
        ));
        let project_key = &project_key[..16];
        let runtime_prefix = format!("openhands-{project_key}-");
        let network = format!("openhands-{project_key}-runtime");
        let endpoint = format!("unix://{}", socket.display());
        let podman = engine == Engine::Podman;
        let images = Images::bundled();
        let env = vec![
            ("CONTAINER_HOST", endpoint.clone().into()),
            ("DOCKER_HOST", endpoint.into()),
            ("DSP_ENGINE_SOCKET", socket.clone().into()),
            ("DSP_POLICY_DIR", storage.join("policies").into()),
            ("DSP_SOCKET_STORAGE", storage.join("socket").into()),
            ("DSP_LOG_STORAGE", storage.join("logs").into()),
            ("DSP_APP_STORAGE", storage.join("canvas").into()),
            ("DSP_PROXY_IMAGE", images.proxy.clone().into()),
            ("DSP_CANVAS_IMAGE", images.canvas.clone().into()),
            ("DSP_RUNTIME_IMAGE", images.runtime().into()),
            (
                "DSP_PROXY_USERNS",
                if podman {
                    "keep-id:uid=65532,gid=65532"
                } else {
                    ""
                }
                .into(),
            ),
            ("DSP_POLICY_DIGEST", "checked-in".into()),
            ("DSP_SOCKET_GROUP", "2375".into()),
            (
                "DSP_ENGINE_GROUP",
                if podman { "65532" } else { "0" }.into(),
            ),
            ("DSP_PROXY_SECURITY_OPT", "no-new-privileges:true".into()),
            ("DSP_PARENT_MOUNT_MODE", "ro".into()),
            ("DSP_RUNTIME_PREFIX", runtime_prefix.clone().into()),
            ("DSP_NETWORK_NAME", network.clone().into()),
        ];
        Ok(Self {
            engine,
            socket,
            storage,
            runtime_prefix,
            network,
            images,
            env,
            stack,
            state_dir,
            name,
        })
    }

    pub(crate) fn set_env(&mut self, key: &'static str, value: impl Into<OsString>) {
        self.env.retain(|(name, _)| *name != key);
        self.env.push((key, value.into()));
    }

    fn get_env(&self, key: &str) -> Option<OsString> {
        self.env
            .iter()
            .find(|(name, _)| *name == key)
            .map(|(_, value)| value.clone())
            .or_else(|| env::var_os(key))
    }

    pub(crate) fn command(&self, program: &str) -> Command {
        let mut command = Command::new(program);
        for name in [
            "DOCKER_CONTEXT",
            "DOCKER_API_VERSION",
            "CONTAINER_CONNECTION",
            "PODMAN_USERNS",
        ] {
            command.env_remove(name);
        }
        command.envs(self.env.iter().map(|(key, value)| (*key, value)));
        command
    }

    pub(crate) fn run(
        &self,
        args: &[impl AsRef<OsStr>],
        timeout: u64,
        check: bool,
    ) -> Result<Output> {
        run(self.command(self.engine.name()).args(args), timeout, check)
    }

    fn assets(&self) -> PathBuf {
        self.storage.join("compose")
    }

    pub(crate) fn install_assets(&self) -> Result<()> {
        storage::install_assets(&self.assets()).context("Cannot prepare bundled Compose files")
    }

    pub(crate) fn compose(&self, args: &[&str], timeout: u64, check: bool) -> Result<Output> {
        let root = self.assets();
        let mut command = match self.engine {
            Engine::Podman => {
                let mut command = self.command("podman-compose");
                command.arg("--in-pod=false");
                command
            }
            Engine::Docker => {
                let mut command = self.command("docker");
                command.arg("compose");
                command
            }
        };
        let compose_file = match self.stack {
            Stack::Canvas => "docker-compose.yml",
            Stack::Workload => "tests/policy-compose.yml",
        };
        run(
            command
                .current_dir(&root)
                .arg("-f")
                .arg(root.join(compose_file))
                .args(["-p", &self.name])
                .args(args),
            timeout,
            check,
        )
    }

    pub(crate) fn preflight(&mut self, starting: bool) -> Result<()> {
        ensure!(
            !getuid().is_root(),
            "Run the launcher as the unprivileged account that owns the engine."
        );
        let podman = self.engine == Engine::Podman;
        let engine = self.engine.name();
        let setup = if podman {
            "Run systemctl --user enable --now podman.socket, or start podman system service."
        } else {
            "Set up rootless Docker and start it with systemctl --user start docker."
        };
        let socket = self.socket.display();
        let meta = match self.socket.metadata() {
            Ok(meta) => meta,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                bail!("Missing {engine} engine socket {socket}. {setup}")
            }
            Err(error) => bail!("Cannot access engine socket {socket}: {error}"),
        };
        ensure!(
            meta.file_type().is_socket() && meta.uid() == getuid().as_raw(),
            "Expected a Unix socket owned by this account at {socket}. {setup}"
        );
        ensure!(
            unix::access(&self.socket, Access::WRITE_OK).is_ok(),
            "Cannot reach the {engine} engine at {socket}. {setup}"
        );
        let format = if podman { "json" } else { "{{json .}}" };
        let info = self.run(&["info", "--format", format], 30, false)?;
        ensure!(
            info.status.success(),
            "Cannot reach the {engine} engine at {socket}. {setup}\n{}",
            stderr(&info).trim_end()
        );
        let details = serde_json::from_slice(&info.stdout).context("Cannot parse engine info")?;
        self.check_engine_info(&details, &meta, starting)
    }

    pub(crate) fn check_engine_info(
        &mut self,
        details: &Value,
        meta: &fs::Metadata,
        starting: bool,
    ) -> Result<()> {
        let rootless = if self.engine == Engine::Podman {
            let host = &details["host"];
            let cpu = host["cgroupControllers"]
                .as_array()
                .is_some_and(|controllers| {
                    controllers.iter().any(|controller| controller == "cpu")
                });
            self.set_env("DSP_CPU_CONTROLLER", if cpu { "true" } else { "false" });
            if host["security"]["selinuxEnabled"] == true {
                self.set_env("DSP_PROXY_SECURITY_OPT", "label=disable");
                self.set_env("DSP_PARENT_MOUNT_MODE", "ro,z");
            }
            host["security"]["rootless"] == true
        } else {
            details["SecurityOptions"].as_array().is_some_and(|opts| {
                opts.iter()
                    .filter_map(Value::as_str)
                    .any(|option| option.split(',').any(|flag| flag == "name=rootless"))
            })
        };
        let socket = self.socket.display();
        ensure!(
            rootless,
            "{socket} does not serve the selected rootless {} engine.",
            self.engine.name()
        );
        ensure!(
            !starting
                || self.engine != Engine::Docker
                || (meta.gid() == getegid().as_raw() && meta.mode() & 0o020 != 0),
            "The non-root policy proxy needs group write access to {socket} through the engine account's primary group. Use rootless Podman."
        );
        Ok(())
    }

    pub(crate) fn locked_storage(&self) -> Result<File> {
        storage::lock(&self.storage)
    }

    pub(crate) fn prepare(&mut self, path: &Path) -> Result<()> {
        let data = resolve(path, self.stack == Stack::Workload)?;
        ensure!(
            !data.starts_with(&self.state_dir)
                && !self.state_dir.starts_with(&data)
                && !self.socket.starts_with(&data),
            "Workload data directory overlaps project storage or the engine socket: {}",
            data.display()
        );
        if self.stack == Stack::Canvas {
            mkdir_private(&data, true)?;
        }
        ensure!(
            data.metadata()
                .is_ok_and(|meta| meta.is_dir() && meta.uid() == getuid().as_raw())
                && unix::access(&data, Access::WRITE_OK | Access::EXEC_OK).is_ok(),
            "Workload data directory must be owned and writable by this account: {}",
            data.display()
        );
        for path in [&self.storage, &self.socket, &data] {
            ensure!(
                !storage::contains_colon(path),
                "Bind mount paths cannot contain a colon: {}",
                path.display()
            );
        }

        let data = data
            .to_str()
            .context("Workload data directory path is not UTF-8")?;
        let policy = match self.stack {
            Stack::Canvas => {
                let app = self.storage.join("canvas");
                let conversations = app.join("conversations");
                let runtime_data = app.join("runtime-data");
                for path in [&app, &conversations, &runtime_data] {
                    owned_dir(path, 0o700)?;
                }
                self.set_env("DSP_WORKSPACE", data);
                let mut policy: Value =
                    serde_saphyr::from_str(include_str!("../policies/runtime.yaml"))?;
                policy["container_name_prefix"] = json!(self.runtime_prefix);
                policy["image_tag_pattern"] = json!(format!("^{}$", self.images.runtime_tag));
                policy["container_config"]["network_mode"] = json!(self.network);
                policy["runtime"]["bind_roots"] = json!([data, conversations, runtime_data]);
                policy
            }
            Stack::Workload => workload_policy(data)?,
        };
        let text = serde_saphyr::to_string(&policy)?;
        self.set_env("DSP_POLICY_DIGEST", digest(&text));
        self.write_policy(text.as_bytes()).with_context(|| {
            format!(
                "Cannot prepare project storage at {}",
                self.storage.display()
            )
        })
    }

    fn write_policy(&self, policy: &[u8]) -> Result<()> {
        for subdir in ["socket", "logs", "policies"] {
            let path = self.storage.join(subdir);
            owned_dir(&path, 0o700)?;
            if self.engine == Engine::Docker && subdir != "policies" {
                unix::chown(&path, None, Some(getegid()))?;
                fs::set_permissions(&path, fs::Permissions::from_mode(0o770))?;
            }
        }
        let policies = self.storage.join("policies");
        atomic_write(&policies.join("workload.yaml"), policy, 0o644)?;
        if self.engine == Engine::Docker {
            fs::set_permissions(policies, fs::Permissions::from_mode(0o755))?;
        }
        Ok(())
    }

    pub(crate) fn service_id(&self, service: &str) -> Result<String> {
        let output = self.run(
            &[
                "ps",
                "-aq",
                "--no-trunc",
                "--filter",
                &format!("label=com.docker.compose.project={}", self.name),
                "--filter",
                &format!("label=com.docker.compose.service={service}"),
            ],
            30,
            true,
        )?;
        Ok(stdout(&output).trim().to_owned())
    }

    pub(crate) fn wait_for_proxy(&self) -> Result<String> {
        self.wait_for_proxy_with_timeout(Duration::from_secs(30))
    }

    pub(crate) fn wait_for_proxy_with_timeout(&self, timeout: Duration) -> Result<String> {
        let deadline = Instant::now() + timeout;
        let parent = self.service_id("parent")?;
        if !parent.is_empty() {
            loop {
                let result = self.run(
                    &[
                        "exec",
                        &parent,
                        "docker",
                        "version",
                        "--format",
                        "{{.Server.APIVersion}}",
                    ],
                    10,
                    false,
                )?;
                if result.status.success() {
                    return Ok(stdout(&result).trim().to_owned());
                }
                if Instant::now() >= deadline {
                    break;
                }
                thread::sleep(Duration::from_secs(1));
            }
        }
        let logs = self.compose(&["logs", "--tail", "30", "docker-socket-policy"], 30, false)?;
        let hint = if self.engine == Engine::Docker {
            " Use rootless Podman if Docker cannot provide the required access."
        } else {
            ""
        };
        bail!(
            "The policy proxy did not become ready. Check engine socket {} and project storage {}.{hint}\n{}",
            self.socket.display(),
            self.storage.display(),
            format!("{}{}", stdout(&logs), stderr(&logs)).trim_end()
        );
    }

    pub(crate) fn start_services(&self) -> Result<()> {
        self.compose(&["config", "--quiet"], 30, true)?;
        if self.stack == Stack::Canvas {
            for (service, image) in [
                ("docker-socket-policy", &self.images.proxy),
                ("parent", &self.images.canvas),
            ] {
                if !self
                    .run(&["image", "inspect", image], 30, false)?
                    .status
                    .success()
                {
                    self.compose(&["build", service], 1200, true)?;
                }
            }
            let runtime = self.runtime_image();
            if !self
                .run(&["image", "inspect", &runtime], 30, false)?
                .status
                .success()
            {
                self.run(
                    &[
                        OsStr::new("build"),
                        OsStr::new("--tag"),
                        OsStr::new(&runtime),
                        self.assets().join("runtime").as_os_str(),
                    ],
                    1200,
                    true,
                )?;
            }
        }
        self.compose(&["up", "-d"], 240, true)?;
        Ok(())
    }

    pub(crate) fn runtime_image(&self) -> String {
        self.images.runtime()
    }

    pub(crate) fn start(&self) -> Result<String> {
        self.start_services()?;
        let api = self.wait_for_proxy()?;
        if self.stack == Stack::Canvas {
            self.wait_for_canvas(Duration::from_secs(120))?;
        }
        Ok(api)
    }

    pub(crate) fn down(&self) -> Result<()> {
        if !self.service_id("parent")?.is_empty() {
            self.compose(&["stop", "parent"], 90, true)?;
        }
        if self.stack == Stack::Canvas {
            let runtimes = self.run(
                &[
                    "ps",
                    "-aq",
                    "--no-trunc",
                    "--filter",
                    &format!("name=^{}", self.runtime_prefix),
                    "--filter",
                    &format!("network={}", self.network),
                ],
                30,
                true,
            )?;
            for runtime in stdout(&runtimes).split_whitespace() {
                self.run(&["rm", "-f", "--ignore", runtime], 30, true)?;
            }
        }
        self.compose(&["down"], 90, true)?;
        Ok(())
    }

    pub(crate) fn url(&self) -> Result<String> {
        let port = self
            .get_env("OPENHANDS_PORT")
            .filter(|port| !port.is_empty())
            .unwrap_or_else(|| "3000".into());
        let port = port
            .to_str()
            .and_then(|port| port.trim().parse::<u16>().ok())
            .filter(|&port| port != 0)
            .context("OPENHANDS_PORT must be between 1 and 65535.")?;
        Ok(format!("http://127.0.0.1:{port}"))
    }

    pub(crate) fn wait_for_canvas(&self, timeout: Duration) -> Result<()> {
        let deadline = Instant::now() + timeout;
        let agent = local_http(2);
        for route in ["/ready", "/canvas/"] {
            let url = format!("{}{route}", self.url()?);
            loop {
                if agent
                    .get(&url)
                    .call()
                    .is_ok_and(|response| response.status() == 200)
                {
                    break;
                }
                ensure!(
                    Instant::now() < deadline,
                    "Agent Canvas did not become ready at {url}. Run openhands-sandbox logs."
                );
                thread::sleep(Duration::from_secs(1));
            }
        }
        Ok(())
    }
}

fn digest(text: impl AsRef<[u8]>) -> String {
    digest_hex(&Sha256::digest(text))
}

fn image_tag(context: &str) -> String {
    let mut hash = Sha256::new();
    for (path, contents) in storage::build_context(context) {
        hash.update(path.as_bytes());
        hash.update([0]);
        hash.update((contents.len() as u64).to_be_bytes());
        hash.update(contents);
    }
    format!("sha256-{}", digest_hex(&hash.finalize()))
}

fn digest_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;

    bytes
        .iter()
        .fold(String::with_capacity(64), |mut hex, byte| {
            write!(hex, "{byte:02x}").expect("writing to a String cannot fail");
            hex
        })
}

fn workload_policy(data: &str) -> Result<Value> {
    let mut policy: Value = serde_saphyr::from_str(include_str!("../policies/workload.yaml"))?;
    let mut binds = policy["volumes"]
        .as_array_mut()
        .into_iter()
        .flatten()
        .filter(|mount| mount["container_path"] == WORKLOAD_TARGET);
    let error = "The workload policy must have one read-write bind to /mnt/data/projects.";
    let mount = binds.next().context(error)?;
    ensure!(
        binds.next().is_none() && mount["read_write"] == true,
        "{error}"
    );
    mount["host_path"] = json!(data);
    Ok(policy)
}

pub(crate) fn local_http(timeout: u64) -> ureq::Agent {
    ureq::Agent::config_builder()
        .proxy(None)
        .timeout_global(Some(Duration::from_secs(timeout)))
        .build()
        .into()
}

pub(crate) fn run(command: &mut Command, timeout: u64, check: bool) -> Result<Output> {
    run_with_input(command, timeout, check, None)
}

pub(crate) fn run_with_input(
    command: &mut Command,
    timeout: u64,
    check: bool,
    input: Option<&[u8]>,
) -> Result<Output> {
    let args = std::iter::once(command.get_program())
        .chain(command.get_args())
        .map(|arg| arg.to_string_lossy())
        .collect::<Vec<_>>()
        .join(" ");
    let mut out = tempfile::tempfile()?;
    let mut err = tempfile::tempfile()?;
    let mut child = command
        .stdout(out.try_clone()?)
        .stderr(err.try_clone()?)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .spawn()
        .with_context(|| format!("Cannot run {args}"))?;
    let mut stdin = child.stdin.take();
    let result = (|| -> Result<_> {
        if let Some((stdin, input)) = stdin.as_mut().zip(input) {
            stdin.write_all(input)?;
        }
        child
            .wait_timeout(Duration::from_secs(timeout))?
            .with_context(|| format!("{args} timed out after {timeout} seconds"))
    })();
    let status = match result {
        Ok(status) => status,
        Err(error) => {
            let _ = child.kill();
            child.wait()?;
            return Err(error);
        }
    };
    let mut output = Output {
        status,
        stdout: Vec::new(),
        stderr: Vec::new(),
    };
    out.rewind()?;
    err.rewind()?;
    out.read_to_end(&mut output.stdout)?;
    err.read_to_end(&mut output.stderr)?;
    if check && !status.success() {
        bail!(
            "{}",
            format!("{args} failed:\n{}{}", stderr(&output), stdout(&output)).trim_end()
        );
    }
    Ok(output)
}

pub(crate) fn stdout(output: &Output) -> std::borrow::Cow<'_, str> {
    String::from_utf8_lossy(&output.stdout)
}

fn stderr(output: &Output) -> std::borrow::Cow<'_, str> {
    String::from_utf8_lossy(&output.stderr)
}

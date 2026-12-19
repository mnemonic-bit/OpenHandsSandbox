#[cfg(unix)]
mod project;
#[cfg(unix)]
mod storage;

use clap::{CommandFactory, Parser, ValueEnum, error::ErrorKind};
use std::{path::PathBuf, process::ExitCode};

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Engine {
    Podman,
    Docker,
}

#[derive(Clone, Copy, ValueEnum)]
enum Action {
    Up,
    Down,
    Status,
    Logs,
}

#[derive(Parser)]
#[command(about = "Start the policy-gated stack on a local rootless container engine.")]
struct Cli {
    #[arg(value_enum, default_value = "up")]
    action: Action,
    #[arg(long, value_enum, default_value = "podman")]
    engine: Engine,
    #[arg(long)]
    engine_socket: Option<PathBuf>,
    #[arg(long)]
    workload_data: Option<PathBuf>,
    #[arg(long, default_value = "openhands-sandbox", value_parser = project_name)]
    project_name: String,
    #[arg(long)]
    state_dir: Option<PathBuf>,
}

fn project_name(value: &str) -> Result<String, &'static str> {
    let alphanumeric = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
    if value.bytes().next().is_some_and(alphanumeric)
        && value
            .bytes()
            .all(|byte| alphanumeric(byte) || matches!(byte, b'-' | b'_'))
    {
        Ok(value.to_owned())
    } else {
        Err(
            "--project-name must start with a lowercase letter or digit and use only lowercase letters, digits, hyphens, and underscores",
        )
    }
}

#[cfg(unix)]
fn launch(cli: Cli) -> anyhow::Result<()> {
    use project::{Project, Stack};
    use std::{
        env,
        io::{self, Write},
    };
    use storage::home;

    let state_dir = match cli.state_dir {
        Some(dir) => dir,
        None => match env::var_os("XDG_STATE_HOME") {
            Some(dir) => PathBuf::from(dir),
            None => home()?.join(".local/state"),
        }
        .join("openhands-sandbox"),
    };
    let mut project = Project::new(
        cli.engine,
        cli.engine_socket,
        state_dir,
        cli.project_name,
        Stack::Canvas,
    )?;
    project.preflight(matches!(cli.action, Action::Up))?;
    let _lock = project.locked_storage()?;
    project.install_assets()?;
    match cli.action {
        Action::Up => {
            let url = project.url()?;
            let data = match cli.workload_data {
                Some(path) => path,
                None => home()?.join("openhands-workspace"),
            };
            project.prepare(&data)?;
            project.start()?;
            println!("Agent Canvas is ready at {url}/canvas/");
        }
        Action::Down => project.down()?,
        Action::Status | Action::Logs => {
            let command = if matches!(cli.action, Action::Status) {
                "ps"
            } else {
                "logs"
            };
            let output = project.compose(&[command], 30, true)?;
            io::stdout().write_all(&output.stdout)?;
            io::stderr().write_all(&output.stderr)?;
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    if cli.engine != Engine::Podman {
        Cli::command()
            .error(
                ErrorKind::InvalidValue,
                "Agent Canvas requires rootless Podman",
            )
            .exit();
    }
    execute(cli)
}

#[cfg(unix)]
fn execute(cli: Cli) -> ExitCode {
    match launch(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error:#}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(unix))]
fn execute(_: Cli) -> ExitCode {
    eprintln!("Agent Canvas requires a Linux host with rootless Podman (use WSL on Windows).");
    ExitCode::FAILURE
}

#[cfg(all(test, unix))]
mod tests;

#[cfg(test)]
mod cli_tests {
    use super::*;

    #[test]
    fn accepts_default_action_and_existing_options() {
        assert!(matches!(
            Cli::try_parse_from(["launcher"]).unwrap().action,
            Action::Up
        ));
        let cli = Cli::try_parse_from([
            "launcher",
            "--engine",
            "podman",
            "logs",
            "--engine-socket",
            "/path/socket",
            "--workload-data",
            "/path/data",
            "--project-name",
            "p-1_x",
            "--state-dir",
            "/path/state",
        ])
        .unwrap();
        assert!(matches!(cli.action, Action::Logs));
        assert_eq!(cli.project_name, "p-1_x");
        assert_eq!(cli.engine_socket.unwrap(), PathBuf::from("/path/socket"));
        assert_eq!(cli.workload_data.unwrap(), PathBuf::from("/path/data"));
        assert_eq!(cli.state_dir.unwrap(), PathBuf::from("/path/state"));
    }

    #[test]
    fn rejects_invalid_project_names() {
        for project in ["", "UPPER", "-leading", "../escape", "has.dot"] {
            assert!(Cli::try_parse_from(["launcher", "--project-name", project]).is_err());
        }
    }
}

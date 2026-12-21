use std::{
    env,
    ffi::OsStr,
    fs::{self, DirBuilder, File, Permissions},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use rustix::{
    fs::{self as unix, FlockOperation, Mode, OFlags},
    io::Errno,
    process::getuid,
};
use tempfile::NamedTempFile;

pub(crate) fn home() -> Result<PathBuf> {
    env::home_dir().context("Cannot determine the home directory")
}

pub(crate) fn resolve(path: &Path, strict: bool) -> Result<PathBuf> {
    let expanded;
    let path = if path.starts_with("~") {
        expanded = home()?.join(path.strip_prefix("~")?);
        &expanded
    } else {
        path
    };
    if strict {
        return Ok(path.canonicalize()?);
    }
    let absolute = std::path::absolute(path_or_dot(path))?;
    resolve_missing(&absolute, 0)
}

fn path_or_dot(path: &Path) -> &Path {
    if path.as_os_str().is_empty() {
        Path::new(".")
    } else {
        path
    }
}

fn resolve_missing(path: &Path, symlinks: u8) -> Result<PathBuf> {
    use std::path::Component::{Normal, ParentDir};

    if symlinks > 40 {
        bail!("Too many symbolic links resolving {}", path.display());
    }
    let mut resolved = PathBuf::from("/");
    for component in path.components() {
        match component {
            ParentDir => {
                resolved.pop();
            }
            Normal(name) => {
                resolved.push(name);
                match fs::read_link(&resolved) {
                    Ok(target) => {
                        resolved.pop();
                        resolved = resolve_missing(&resolved.join(target), symlinks + 1)?;
                    }
                    Err(error)
                        if matches!(
                            error.kind(),
                            io::ErrorKind::NotFound
                                | io::ErrorKind::InvalidInput
                                | io::ErrorKind::NotADirectory
                                | io::ErrorKind::PermissionDenied
                        ) => {}
                    Err(error) => return Err(error.into()),
                }
            }
            _ => {}
        }
    }
    Ok(resolved)
}

pub(crate) fn mkdir_private(path: &Path, recursive: bool) -> io::Result<()> {
    match DirBuilder::new()
        .recursive(recursive)
        .mode(0o700)
        .create(path)
    {
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists && path.is_dir() => Ok(()),
        result => result,
    }
}

pub(crate) fn lock(path: &Path) -> Result<File> {
    let directory = (|| -> Result<File> {
        mkdir_private(path, true)?;
        Ok(unix::open(
            path,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )?
        .into())
    })()
    .with_context(|| format!("Cannot open project storage {}", path.display()))?;
    let meta = directory.metadata()?;
    if meta.uid() != getuid().as_raw() || meta.mode() & 0o077 != 0 {
        bail!(
            "Project storage must be private to this account: {}",
            path.display()
        );
    }
    match unix::flock(&directory, FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => Ok(directory),
        Err(Errno::WOULDBLOCK) => bail!(
            "Another launcher is using project storage {}.",
            path.display()
        ),
        Err(error) => Err(error.into()),
    }
}

pub(crate) fn owned_dir(path: &Path, mode: u32) -> Result<()> {
    mkdir_private(path, false)?;
    let meta = path.symlink_metadata()?;
    if !meta.is_dir() || meta.uid() != getuid().as_raw() {
        bail!(
            "Expected a project directory owned by this account: {}",
            path.display()
        );
    }
    fs::set_permissions(path, Permissions::from_mode(mode))?;
    Ok(())
}

pub(crate) fn atomic_write(path: &Path, contents: &[u8], mode: u32) -> Result<()> {
    let mut pending = NamedTempFile::new_in(path.parent().context("Missing parent directory")?)?;
    pending.write_all(contents)?;
    pending
        .as_file()
        .set_permissions(Permissions::from_mode(mode))?;
    pending.persist(path)?;
    Ok(())
}

const ASSETS: &[(&str, &[u8])] = &[
    (
        "docker-compose.yml",
        include_bytes!("../docker-compose.yml"),
    ),
    ("canvas/Dockerfile", include_bytes!("../canvas/Dockerfile")),
    (
        "canvas/runtime-network.patch",
        include_bytes!("../canvas/runtime-network.patch"),
    ),
    (
        "runtime/Dockerfile",
        include_bytes!("../runtime/Dockerfile"),
    ),
    ("proxy/Dockerfile", include_bytes!("../proxy/Dockerfile")),
    (
        "proxy/0001-reserve-runtime-container-names.patch",
        include_bytes!("../proxy/0001-reserve-runtime-container-names.patch"),
    ),
    (
        "tests/policy-compose.yml",
        include_bytes!("../tests/policy-compose.yml"),
    ),
];

pub(crate) fn build_context(context: &str) -> impl Iterator<Item = (&'static str, &'static [u8])> {
    ASSETS.iter().copied().filter(move |(path, _)| {
        path.split_once('/')
            .is_some_and(|(directory, _)| directory == context)
    })
}

pub(crate) fn install_assets(root: &Path) -> Result<()> {
    owned_dir(root, 0o700)?;
    for directory in ["canvas", "proxy", "runtime", "tests"] {
        owned_dir(&root.join(directory), 0o700)?;
    }
    for (relative, contents) in ASSETS {
        let destination = root.join(relative);
        let unchanged = destination
            .symlink_metadata()
            .is_ok_and(|meta| meta.is_file() && meta.uid() == getuid().as_raw())
            && fs::read(&destination).is_ok_and(|existing| existing == *contents);
        if !unchanged {
            atomic_write(&destination, contents, 0o600)?;
        }
    }
    Ok(())
}

pub(crate) fn contains_colon(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    OsStr::new(path).as_bytes().contains(&b':')
}

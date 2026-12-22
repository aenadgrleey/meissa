use anyhow::{Context, Result, ensure};
use meissa_sdk::machine::Machine;
use std::{
    fs::{self, DirBuilder, File},
    os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt},
    path::Path,
};
use tokio::{
    net::UnixListener,
    signal::unix::{SignalKind, signal},
};

struct SocketPath<'a>(&'a Path);
impl Drop for SocketPath<'_> {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.0);
    }
}

pub fn lock(root: &Path) -> Result<File> {
    DirBuilder::new().recursive(true).mode(0o700).create(root)?;
    let metadata = root.symlink_metadata()?;
    ensure!(
        metadata.is_dir()
            && metadata.uid() == rustix::process::geteuid().as_raw()
            && metadata.mode() & 0o022 == 0,
        "Meissa requires a user-owned directory without group or other write access"
    );
    // Acquire the lock before touching a socket left by an interrupted host.
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(root.join("machine.lock"))?;
    lock.try_lock()
        .context("A Meissa Machine is already running")?;
    Ok(lock)
}

pub async fn run(root: &Path, path: &Path) -> Result<()> {
    let _lock = lock(root)?;
    if let Ok(meta) = path.symlink_metadata() {
        ensure!(
            meta.file_type().is_socket(),
            "Expected a Unix socket at {}",
            path.display()
        );
        ensure!(
            std::os::unix::net::UnixStream::connect(path)
                .is_err_and(|e| e.kind() == std::io::ErrorKind::ConnectionRefused),
            "Meissa endpoint is in use"
        );
        fs::remove_file(path)?;
    }
    let mut machine = Machine::open(&root.join("machine.db"))?;
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let listener = UnixListener::bind(path)?;
    let _endpoint = SocketPath(path);
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    eprintln!("Machine listening at {}", path.display());
    loop {
        tokio::select! {
            done = machine.wait() => return done,
            _ = terminate.recv() => break,
            _ = interrupt.recv() => break,
            accepted = listener.accept() => {
                let (peer, _) = accepted?;
                // A rejected peer must not terminate the host.
                let _ = machine.accept(peer);
            }
        }
    }
    drop(listener);
    machine.shutdown().await
}

use crate::session::Session;
use anyhow::{Context, Result, ensure};
use dialog_orchestrator::{MachineOrchestrator, MachineStore};
use meissa_core::Connection;
use std::{
    fs::{self, DirBuilder, File},
    os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt},
    path::Path,
};
use tokio::{
    net::UnixListener,
    signal::unix::{SignalKind, signal},
    task::JoinSet,
};
use tokio_util::sync::CancellationToken;

struct SocketPath<'a>(&'a Path);
impl Drop for SocketPath<'_> {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.0);
    }
}

pub async fn run(root: &Path, path: &Path) -> Result<()> {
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
    let store = MachineStore::open(&root.join("machine.db"))?;
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let listener = UnixListener::bind(path)?;
    let _endpoint = SocketPath(path);
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    let shutdown = CancellationToken::new();
    let mut machine = tokio::spawn(MachineOrchestrator::new(store.clone()).run(shutdown.clone()));
    let mut clients = JoinSet::new();
    eprintln!("Machine listening at {}", path.display());
    loop {
        tokio::select! {
            done = &mut machine => return done?,
            _ = terminate.recv() => break,
            _ = interrupt.recv() => break,
            _ = clients.join_next(), if !clients.is_empty() => {},
            accepted = listener.accept() => {
                let (peer, _) = accepted?;
                let store = store.clone();
                clients.spawn(async move {
                    let socket = Connection::new(peer)?;
                    Session::new(store).serve(socket).await
                });
            }
        }
    }
    drop(listener);
    clients.shutdown().await;
    shutdown.cancel();
    machine.await?
}

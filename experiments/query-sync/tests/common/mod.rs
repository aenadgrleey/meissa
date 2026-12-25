//! A relay that breaks connections after a random number of bytes, usually in
//! the middle of a line.
use std::io::{Read, Write};
use std::net::Shutdown;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

pub struct Cutter {
    pub path: PathBuf,
    target: Arc<Mutex<PathBuf>>,
    calm: Arc<AtomicBool>,
}

impl Cutter {
    pub fn new(path: PathBuf, target: &Path, seed: u64) -> Self {
        let listener = UnixListener::bind(&path).unwrap();
        let target = Arc::new(Mutex::new(target.to_owned()));
        let calm = Arc::new(AtomicBool::new(false));
        let (to, quiet) = (target.clone(), calm.clone());
        std::thread::spawn(move || {
            let mut rng = fastrand::Rng::with_seed(seed);
            for near in listener.incoming().flatten() {
                if to.lock().unwrap().as_os_str().is_empty() {
                    break;
                }
                let far = UnixStream::connect(&*to.lock().unwrap());
                let Ok(far) = far else { continue };
                let mut budget = || match quiet.load(Ordering::SeqCst) {
                    true => usize::MAX,
                    false => 1 << rng.u32(6..15),
                };
                let (up, down) = (budget(), budget());
                pump(near.try_clone().unwrap(), far.try_clone().unwrap(), up);
                pump(far, near, down);
            }
        });
        Self { path, target, calm }
    }
    pub fn aim(&self, target: &Path) {
        *self.target.lock().unwrap() = target.to_owned();
    }
    pub fn calm(&self) {
        self.calm.store(true, Ordering::SeqCst);
    }
}

impl Drop for Cutter {
    fn drop(&mut self) {
        self.aim(Path::new(""));
        let _ = UnixStream::connect(&self.path);
    }
}

fn pump(mut from: UnixStream, mut to: UnixStream, mut budget: usize) {
    std::thread::spawn(move || {
        let mut buffer = [0; 4096];
        while budget > 0 {
            let want = budget.min(buffer.len());
            match from.read(&mut buffer[..want]) {
                Ok(n) if n > 0 && to.write_all(&buffer[..n]).is_ok() => budget -= n,
                _ => break,
            }
        }
        let _ = from.shutdown(Shutdown::Both);
        let _ = to.shutdown(Shutdown::Both);
    });
}

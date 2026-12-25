//! One end of a Unix socket. A frame is a four-byte length and JSON, optionally deflated with
//! a history shared by all frames in that direction.
use anyhow::{Context, Result, ensure};
use flate2::{Compress, Compression, Decompress, FlushCompress, FlushDecompress};
use serde::{Serialize, de::DeserializeOwned};
use std::{
    io::{Read, Write},
    os::unix::net::{UnixListener, UnixStream},
    sync::mpsc::{Receiver, channel},
    time::Duration,
};

pub struct Link {
    out: UnixStream,
    inbox: Receiver<Vec<u8>>,
    zip: Option<(Compress, Decompress)>,
    pub sent: Traffic,
    received: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Traffic {
    pub bytes: u64,
    pub frames: u64,
}

pub fn pair(deflate: bool) -> Result<(Link, Link)> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("s");
    let listener = UnixListener::bind(&path)?;
    let one = UnixStream::connect(&path)?;
    let (two, _) = listener.accept()?;
    Ok((Link::new(one, deflate)?, Link::new(two, deflate)?))
}

impl Link {
    fn new(out: UnixStream, deflate: bool) -> Result<Self> {
        let mut read = out.try_clone()?;
        let (frames, inbox) = channel();
        // Keeps draining, so a large frame cannot block its writer.
        std::thread::spawn(move || {
            let mut length = [0; 4];
            while read.read_exact(&mut length).is_ok() {
                let mut frame = vec![0; u32::from_be_bytes(length) as usize];
                if read.read_exact(&mut frame).is_err() || frames.send(frame).is_err() {
                    break;
                }
            }
        });
        let zip = deflate.then(|| {
            let level = Compression::default();
            (Compress::new(level, false), Decompress::new(false))
        });
        Ok(Self {
            out,
            inbox,
            zip,
            sent: Traffic::default(),
            received: 0,
        })
    }

    pub fn send(&mut self, message: &impl Serialize) -> Result<()> {
        let mut body = serde_json::to_vec(message)?;
        if let Some((zip, _)) = &mut self.zip {
            let mut packed = Vec::with_capacity(body.len() + 256);
            let before = zip.total_in();
            zip.compress_vec(&body, &mut packed, FlushCompress::Sync)?;
            ensure!(
                zip.total_in() - before == body.len() as u64,
                "Partly packed"
            );
            body = packed;
        }
        self.out.write_all(&(body.len() as u32).to_be_bytes())?;
        self.out.write_all(&body)?;
        self.sent.bytes += 4 + body.len() as u64;
        self.sent.frames += 1;
        Ok(())
    }

    /// Keep counting on a new connection.
    pub fn replace(&mut self, mut link: Link) {
        link.sent = self.sent;
        link.received = self.received;
        *self = link;
    }

    /// Frames the peer wrote that nobody read before the connection broke.
    pub fn skip_lost(&mut self, peer: &Link) {
        self.received = peer.sent.frames;
    }

    /// The next frame, if the peer has written one we have not read.
    pub fn next<T: DeserializeOwned>(&mut self, peer: &Link) -> Result<Option<T>> {
        if self.received == peer.sent.frames {
            return Ok(None);
        }
        let mut body = self
            .inbox
            .recv_timeout(Duration::from_secs(5))
            .context("The frame never arrived")?;
        self.received += 1;
        if let Some((_, unzip)) = &mut self.zip {
            let mut plain = Vec::with_capacity(1024);
            let start = unzip.total_in();
            loop {
                let used = (unzip.total_in() - start) as usize;
                let before = plain.len();
                plain.reserve(1024);
                unzip.decompress_vec(&body[used..], &mut plain, FlushDecompress::Sync)?;
                if used == body.len() && plain.len() == before {
                    break;
                }
            }
            body = plain;
        }
        Ok(Some(serde_json::from_slice(&body)?))
    }
}

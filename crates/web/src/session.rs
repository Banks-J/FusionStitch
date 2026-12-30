// SPDX-License-Identifier: GPL-3.0-only
//! One open browser page. Recordings stay on the browser's side; the page sends
//! the pieces that are asked for.

use crate::{api, Shared};
use axum::extract::ws::{Message, WebSocket};
use bytes::Bytes;
use fusionstitch_core::{calib::Calibration, motion::Motion, video::Input};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, VecDeque},
    io::{self, Read, Seek, SeekFrom},
    sync::{
        atomic::{AtomicBool, AtomicU32, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio::{
    runtime::Handle,
    sync::{mpsc, oneshot},
};

/// Longest wait for the page to answer; a busy tab can be slow.
const PATIENCE: Duration = Duration::from_secs(60);
/// Files are fetched in pieces of this size, starting at multiples of it.
pub const PIECE: u64 = 1 << 20;
/// Pieces kept per page. FFmpeg reads a file's index again for every start.
const KEPT: usize = 48;

/// An opened pair of recordings.
pub struct Clip {
    pub front: Vec<Input>,
    pub back: Vec<Input>,
    pub calibration: Calibration,
    pub motion: Option<Motion>,
    pub fps: String,
    pub frames: u64,
}

#[derive(Default)]
struct Requests {
    waiting: HashMap<u32, oneshot::Sender<Bytes>>,
    closed: bool,
}

pub struct Session {
    pub token: String,
    sizes: Mutex<HashMap<u32, u64>>,
    outbox: mpsc::UnboundedSender<Message>,
    requests: Mutex<Requests>,
    counter: AtomicU32,
    /// Recently used pieces, newest last.
    kept: Mutex<VecDeque<((u32, u64), Bytes)>>,
    pub clip: Mutex<Option<Arc<Clip>>>,
    pub export: Mutex<Option<api::Export>>,
    pub cancel: AtomicBool,
    /// Takes the packets of a video that the page encodes itself.
    pub packets: Mutex<Option<mpsc::Sender<api::Packet>>>,
    pub assembly: Mutex<Option<api::Assembly>>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Incoming {
    /// Announces files by number and size. Names are not needed.
    Files {
        files: Vec<(u32, u64)>,
    },
    Open(api::Open),
    /// The page could not read a piece of a file.
    Unreadable {
        request: u32,
    },
    Cancel,
    /// All packets of a video have been sent.
    PacketsDone,
}

/// Marks a binary message as a video packet instead of an answer.
const PACKET: u32 = u32::MAX;

fn new_token() -> String {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).expect("the system provides random numbers");
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub async fn run(app: Shared, socket: WebSocket) {
    let (mut send, mut receive) = socket.split();
    let (outbox, mut queue) = mpsc::unbounded_channel();
    let session = Arc::new(Session {
        token: new_token(),
        sizes: Mutex::default(),
        outbox,
        requests: Mutex::default(),
        counter: AtomicU32::new(0),
        kept: Mutex::default(),
        clip: Mutex::default(),
        export: Mutex::default(),
        cancel: AtomicBool::new(false),
        packets: Mutex::default(),
        assembly: Mutex::default(),
    });
    app.sessions.lock().unwrap().insert(session.token.clone(), session.clone());
    session.tell(json!({
        "type": "session", "token": session.token, "version": env!("CARGO_PKG_VERSION"),
    }));
    let writer = tokio::spawn(async move {
        while let Some(message) = queue.recv().await {
            if send.send(message).await.is_err() {
                break;
            }
        }
    });
    while let Some(Ok(message)) = receive.next().await {
        match message {
            Message::Binary(data) if data.len() >= 4 => {
                let request = u32::from_le_bytes(data[..4].try_into().unwrap());
                if request == PACKET {
                    let to = session.packets.lock().unwrap().clone();
                    if let (Some(to), Some(packet)) = (to, api::Packet::parse(&data)) {
                        // Waits while the download is slower than the encoder.
                        if to.send(packet).await.is_err() {
                            session.packets.lock().unwrap().take();
                        }
                    }
                    continue;
                }
                let waiting = session.requests.lock().unwrap().waiting.remove(&request);
                if let Some(answer) = waiting {
                    let _ = answer.send(data.slice(4..));
                }
            }
            Message::Text(text) => match serde_json::from_str(&text) {
                Ok(Incoming::Files { files }) => session.sizes.lock().unwrap().extend(files),
                Ok(Incoming::Open(open)) => {
                    let (session, port) = (session.clone(), app.port);
                    tokio::task::spawn_blocking(move || api::open(&session, port, open));
                }
                Ok(Incoming::Unreadable { request }) => {
                    session.requests.lock().unwrap().waiting.remove(&request);
                }
                Ok(Incoming::Cancel) => {
                    session.cancel.store(true, Ordering::Relaxed);
                    session.packets.lock().unwrap().take();
                }
                Ok(Incoming::PacketsDone) => {
                    let to = session.packets.lock().unwrap().take();
                    if let Some(to) = to {
                        let _ = to.send(api::Packet::end()).await;
                    }
                }
                Err(_) => {}
            },
            Message::Close(_) => break,
            _ => {}
        }
    }
    // Anything still waiting for the page fails now instead of hanging.
    app.sessions.lock().unwrap().remove(&session.token);
    session.cancel.store(true, Ordering::Relaxed);
    session.packets.lock().unwrap().take();
    let mut requests = session.requests.lock().unwrap();
    requests.closed = true;
    requests.waiting.clear();
    writer.abort();
}

impl Session {
    /// Sends a JSON message to the page.
    pub fn tell(&self, message: Value) {
        let _ = self.outbox.send(Message::Text(message.to_string().into()));
    }

    pub fn size(&self, file: u32) -> Option<u64> {
        self.sizes.lock().unwrap().get(&file).copied()
    }

    /// Returns one piece of a file, from memory if it was used recently.
    pub async fn piece(&self, file: u32, number: u64) -> io::Result<Bytes> {
        let key = (file, number);
        {
            let mut kept = self.kept.lock().unwrap();
            if let Some(i) = kept.iter().position(|(k, _)| *k == key) {
                let hit = kept.remove(i).expect("just found");
                let data = hit.1.clone();
                kept.push_back(hit);
                return Ok(data);
            }
        }
        let size = self.size(file).ok_or_else(|| io::Error::other("unknown file"))?;
        let from = number * PIECE;
        let data = self.read(file, from, PIECE.min(size.saturating_sub(from))).await?;
        let mut kept = self.kept.lock().unwrap();
        kept.push_back((key, data.clone()));
        if kept.len() > KEPT {
            kept.pop_front();
        }
        Ok(data)
    }

    /// Asks the page for part of a file.
    async fn read(&self, file: u32, offset: u64, length: u64) -> io::Result<Bytes> {
        let gone = || io::Error::other("the page can't read the recording any more");
        let request = self.counter.fetch_add(1, Ordering::Relaxed);
        let (answer, result) = oneshot::channel();
        {
            let mut requests = self.requests.lock().unwrap();
            if requests.closed {
                return Err(gone());
            }
            requests.waiting.insert(request, answer);
        }
        self.tell(json!({
            "type": "read", "request": request, "file": file, "offset": offset, "length": length,
        }));
        let data = tokio::time::timeout(PATIENCE, result).await.map_err(|_| gone())?;
        let data = data.map_err(|_| gone())?;
        if data.len() as u64 == length {
            Ok(data)
        } else {
            Err(gone())
        }
    }

    /// Opens a file for ordinary reading. Only for use outside async code.
    pub fn open(self: &Arc<Self>, file: u32) -> io::Result<RemoteFile> {
        let size = self.size(file).ok_or_else(|| io::Error::other("unknown file"))?;
        let session = self.clone();
        Ok(RemoteFile {
            session,
            runtime: Handle::current(),
            file,
            size,
            at: 0,
            block: Bytes::new(),
            block_at: 0,
        })
    }
}

/// A file on the browser's side that reads like a local one.
pub struct RemoteFile {
    session: Arc<Session>,
    runtime: Handle,
    file: u32,
    size: u64,
    at: u64,
    block: Bytes,
    block_at: u64,
}

impl Read for RemoteFile {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.at >= self.size || out.is_empty() {
            return Ok(0);
        }
        let end = self.block_at + self.block.len() as u64;
        if !(self.block_at..end).contains(&self.at) {
            let number = self.at / PIECE;
            self.block = self.runtime.block_on(self.session.piece(self.file, number))?;
            self.block_at = number * PIECE;
        }
        let from = (self.at - self.block_at) as usize;
        let n = out.len().min(self.block.len() - from);
        out[..n].copy_from_slice(&self.block[from..from + n]);
        self.at += n as u64;
        Ok(n)
    }
}

impl Seek for RemoteFile {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let at = match to {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::End(n) => self.size.checked_add_signed(n),
            SeekFrom::Current(n) => self.at.checked_add_signed(n),
        };
        self.at = at.ok_or_else(|| io::Error::other("position out of range"))?;
        Ok(self.at)
    }
}

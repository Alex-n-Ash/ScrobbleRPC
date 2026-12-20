//! Minimal client for Discord's local RPC (IPC) protocol, which any program can use
//! to set a Rich Presence for the user running the Discord desktop client.
//!
//! Each message is a frame: opcode (u32 LE), payload length (u32 LE), JSON payload.

use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};

const OP_HANDSHAKE: u32 = 0;
const OP_FRAME: u32 = 1;
const OP_CLOSE: u32 = 2;
const OP_PING: u32 = 3;
const OP_PONG: u32 = 4;

/// How long to wait for Discord to answer before giving up on the connection.
/// Without a limit a stuck Discord would block the worker, and with it quitting.
const REPLY_TIMEOUT: Duration = Duration::from_secs(10);

trait Stream: Read + Write + Send {
    /// Waits until data can be read, up to `timeout`. Returns false on timeout.
    fn wait_readable(&self, timeout: Duration) -> io::Result<bool>;
}

#[cfg(windows)]
impl Stream for std::fs::File {
    fn wait_readable(&self, timeout: Duration) -> io::Result<bool> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::Pipes::PeekNamedPipe;

        // The pipe is opened for blocking I/O, which has no read timeout, so poll instead.
        let deadline = Instant::now() + timeout;
        loop {
            let mut available = 0u32;
            let ok = unsafe {
                PeekNamedPipe(
                    self.as_raw_handle() as _,
                    std::ptr::null_mut(),
                    0,
                    std::ptr::null_mut(),
                    &mut available,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error()); // pipe closed
            }
            if available > 0 {
                return Ok(true);
            }
            if Instant::now() >= deadline {
                return Ok(false);
            }
            std::thread::sleep(Duration::from_millis(15));
        }
    }
}

#[cfg(unix)]
impl Stream for std::os::unix::net::UnixStream {
    fn wait_readable(&self, timeout: Duration) -> io::Result<bool> {
        // Reads have a timeout set on the socket itself
        self.set_read_timeout(Some(timeout))?;
        Ok(true)
    }
}

pub struct DiscordIpc {
    stream: Box<dyn Stream>,
    /// Username of the Discord account we're connected to
    pub user: Option<String>,
}

static NONCE: AtomicU64 = AtomicU64::new(1);

impl DiscordIpc {
    /// Connects to the running Discord client and performs the handshake.
    pub fn connect(client_id: &str) -> Result<Self> {
        let stream = open_socket()?;
        let mut ipc = Self { stream, user: None };
        ipc.send(OP_HANDSHAKE, &json!({ "v": 1, "client_id": client_id }))?;
        let (op, payload) = ipc.recv()?;
        match op {
            OP_FRAME if payload["evt"] == "READY" => {
                let user = &payload["data"]["user"];
                ipc.user = user["global_name"]
                    .as_str()
                    .or(user["username"].as_str())
                    .map(str::to_owned);
                log::info!(
                    "Connected to Discord as {}",
                    ipc.user.as_deref().unwrap_or("?")
                );
                Ok(ipc)
            }
            OP_CLOSE => bail!("Discord refused the connection: {}", payload["message"]),
            _ => bail!("Unexpected handshake response: {payload}"),
        }
    }

    /// Sets the activity, or clears it when `activity` is `None`.
    pub fn set_activity(&mut self, activity: Option<&Value>) -> Result<()> {
        let mut args = json!({ "pid": std::process::id() });
        if let Some(activity) = activity {
            args["activity"] = activity.clone();
        }
        let nonce = NONCE.fetch_add(1, Ordering::Relaxed).to_string();
        self.send(
            OP_FRAME,
            &json!({ "cmd": "SET_ACTIVITY", "args": args, "nonce": nonce }),
        )?;

        let deadline = Instant::now() + REPLY_TIMEOUT;
        loop {
            if Instant::now() >= deadline {
                bail!(
                    "Discord didn't answer within {} seconds",
                    REPLY_TIMEOUT.as_secs()
                );
            }
            let (op, payload) = self.recv()?;
            match op {
                OP_PING => self.send(OP_PONG, &payload)?,
                OP_CLOSE => bail!("Discord closed the connection: {}", payload["message"]),
                OP_FRAME if payload["nonce"] == nonce.as_str() => {
                    if payload["evt"] == "ERROR" {
                        // The connection is still fine, Discord just rejected this activity.
                        log::error!(
                            "Discord rejected the activity: {}",
                            payload["data"]["message"]
                        );
                    }
                    return Ok(());
                }
                _ => {} // unrelated event, keep waiting for our reply
            }
        }
    }

    fn send(&mut self, op: u32, payload: &Value) -> Result<()> {
        let body = serde_json::to_vec(payload)?;
        let mut frame = Vec::with_capacity(8 + body.len());
        frame.extend_from_slice(&op.to_le_bytes());
        frame.extend_from_slice(&(body.len() as u32).to_le_bytes());
        frame.extend_from_slice(&body);
        self.stream
            .write_all(&frame)
            .context("writing to Discord IPC")?;
        self.stream.flush()?;
        Ok(())
    }

    fn recv(&mut self) -> Result<(u32, Value)> {
        if !self
            .stream
            .wait_readable(REPLY_TIMEOUT)
            .context("reading from Discord IPC")?
        {
            bail!(
                "Discord didn't answer within {} seconds",
                REPLY_TIMEOUT.as_secs()
            );
        }
        let mut header = [0u8; 8];
        self.stream
            .read_exact(&mut header)
            .context("reading from Discord IPC")?;
        let op = u32::from_le_bytes(header[0..4].try_into().unwrap());
        let len = u32::from_le_bytes(header[4..8].try_into().unwrap()) as usize;
        if len > 16 * 1024 * 1024 {
            bail!("Discord IPC frame too large ({len} bytes)");
        }
        let mut body = vec![0u8; len];
        self.stream.read_exact(&mut body)?;
        Ok((op, serde_json::from_slice(&body).unwrap_or(Value::Null)))
    }
}

/// Looks up the public name of a Discord application, which Discord shows after "Playing".
pub fn application_name(client_id: &str) -> Option<String> {
    let url = format!("https://discord.com/api/v10/applications/{client_id}/rpc");
    let json: Value = crate::scrobbler::http_agent()
        .get(&url)
        .call()
        .ok()?
        .into_json()
        .ok()?;
    json["name"].as_str().map(str::to_owned)
}

#[cfg(windows)]
fn open_socket() -> Result<Box<dyn Stream>> {
    for i in 0..10 {
        let path = format!(r"\\.\pipe\discord-ipc-{i}");
        if let Ok(file) = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
        {
            return Ok(Box::new(file));
        }
    }
    Err(anyhow!("Discord is not running"))
}

#[cfg(unix)]
fn open_socket() -> Result<Box<dyn Stream>> {
    use std::os::unix::net::UnixStream;
    use std::path::PathBuf;

    let base = ["XDG_RUNTIME_DIR", "TMPDIR", "TMP", "TEMP"]
        .iter()
        .find_map(|v| std::env::var_os(v))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    // Regular install, Flatpak and Snap locations
    let dirs = [
        base.clone(),
        base.join("app/com.discordapp.Discord"),
        base.join("snap.discord"),
    ];

    for dir in &dirs {
        for i in 0..10 {
            if let Ok(stream) = UnixStream::connect(dir.join(format!("discord-ipc-{i}"))) {
                stream.set_read_timeout(Some(REPLY_TIMEOUT))?;
                return Ok(Box::new(stream));
            }
        }
    }
    Err(anyhow!("Discord is not running"))
}

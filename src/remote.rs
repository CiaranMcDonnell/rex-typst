//! A socket a running preview answers on, so Rex actions can drive it: the
//! Lua module's palette search asks it for matches and tells it which to
//! show. Each request and reply is one line of JSON.
//!
//! The socket is /tmp/rex-typst-UID/PID.sock: a fixed place, so the server's
//! Lua and the preview agree on it whatever their environments, and named by
//! the preview's process ID, which Rex reports for each pane.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};

use serde_json::Value;

/// A request from a client, and where its reply goes.
pub struct Request {
    pub body: Value,
    pub reply: Sender<Value>,
}

#[cfg(unix)]
fn dir() -> PathBuf {
    // SAFETY: getuid has no preconditions and can't fail.
    let uid = unsafe { libc::getuid() };
    PathBuf::from(format!("/tmp/rex-typst-{uid}"))
}

#[cfg(unix)]
fn socket_path(pid: u32) -> PathBuf {
    dir().join(format!("{pid}.sock"))
}

/// Removes the socket when the preview ends.
pub struct Listener {
    #[cfg(unix)]
    path: PathBuf,
}

impl Drop for Listener {
    fn drop(&mut self) {
        #[cfg(unix)]
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Listen for requests. None where it can't, which leaves the preview
/// working, just without the palette search.
#[cfg(unix)]
pub fn listen() -> Option<(Listener, Receiver<Request>)> {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    use std::os::unix::net::UnixListener;
    use std::time::Duration;

    let dir = dir();
    let _ = std::fs::DirBuilder::new().mode(0o700).create(&dir);
    // Only a directory of our own, that no one else can get into: /tmp is
    // shared, and anyone could have made it first.
    let meta = std::fs::symlink_metadata(&dir).ok()?;
    // SAFETY: as above.
    if !meta.is_dir() || meta.uid() != unsafe { libc::getuid() } {
        return None;
    }
    if meta.permissions().mode() & 0o077 != 0 {
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).ok()?;
    }
    let path = socket_path(std::process::id());
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).ok()?;
    let (tx, rx) = mpsc::channel::<Request>();
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut conn) = conn else { continue };
            let tx = tx.clone();
            std::thread::spawn(move || {
                let _ = conn.set_read_timeout(Some(Duration::from_secs(5)));
                let mut line = String::new();
                if BufReader::new(&conn).read_line(&mut line).is_err() {
                    return;
                }
                let reply = match serde_json::from_str::<Value>(&line) {
                    Ok(body) => {
                        let (reply_tx, reply_rx) = mpsc::channel();
                        if tx.send(Request { body, reply: reply_tx }).is_err() {
                            return;
                        }
                        reply_rx
                            .recv_timeout(Duration::from_secs(10))
                            .unwrap_or_else(|_| serde_json::json!({ "error": "the preview didn't answer" }))
                    }
                    Err(e) => serde_json::json!({ "error": format!("bad request: {e}") }),
                };
                let _ = writeln!(conn, "{reply}");
            });
        }
    });
    Some((Listener { path }, rx))
}

#[cfg(not(unix))]
pub fn listen() -> Option<(Listener, Receiver<Request>)> {
    None
}

/// Send one request to the preview with process ID `pid` and print its reply.
#[cfg(unix)]
pub fn client(pid: u32, request: &str) -> anyhow::Result<()> {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    use anyhow::Context;

    let body: Value = serde_json::from_str(request).context("the request isn't JSON")?;
    let path = socket_path(pid);
    let mut conn = UnixStream::connect(&path).with_context(|| format!("no preview answers at {}", path.display()))?;
    conn.set_read_timeout(Some(Duration::from_secs(15)))?;
    writeln!(conn, "{body}")?;
    let mut line = String::new();
    BufReader::new(&conn).read_line(&mut line)?;
    print!("{line}");
    Ok(())
}

#[cfg(not(unix))]
pub fn client(_pid: u32, _request: &str) -> anyhow::Result<()> {
    anyhow::bail!("--remote needs a Unix system")
}

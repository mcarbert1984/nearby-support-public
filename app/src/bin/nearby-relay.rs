#[path = "directory/mod.rs"]
mod directory;

use std::{
    collections::{hash_map::Entry, HashMap},
    io::{self, Read, Write},
    net::{Shutdown, SocketAddr, TcpListener, TcpStream},
    path::Path,
    sync::{
        atomic::{AtomicUsize, Ordering::Relaxed},
        mpsc::{self, SyncSender},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use nearby_support::relay_protocol::*;

use directory::Directory;

type Route = [u8; ROUTE_LEN];
type RouteKey = (bool, Route);
type Waiting = Mutex<HashMap<RouteKey, SyncSender<TcpStream>>>;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const WAIT_POLL: Duration = Duration::from_millis(500);
const MAX_CONNECTIONS: usize = 128;

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let command = args
        .next()
        .context("Usage: nearby-relay <listen-IP:port> [directory-path]")?;
    if command == "--directory-pin" {
        let path = args.next().context("Specify the relay directory path.")?;
        let (_, public) = directory::load_identity(Path::new(&path))?;
        println!("{}", URL_SAFE_NO_PAD.encode(public));
        return Ok(());
    }
    let address = command
        .parse::<SocketAddr>()
        .context("Enter a listen address such as 0.0.0.0:443")?;
    let directory = args
        .next()
        .map(|path| Directory::open(Path::new(&path)))
        .transpose()?;
    let listener = TcpListener::bind(address)?;
    println!(
        "Nearby Support relay listening on {}",
        listener.local_addr()?
    );
    serve_with_directory(listener, None, directory.map(Arc::new))
}

#[cfg(test)]
pub fn serve(listener: TcpListener, limit: Option<usize>) -> Result<()> {
    serve_with_directory(listener, limit, None)
}

#[cfg(test)]
pub fn serve_directory(
    listener: TcpListener,
    limit: Option<usize>,
    directory: &Path,
) -> Result<()> {
    serve_with_directory(listener, limit, Some(Arc::new(Directory::open(directory)?)))
}

fn serve_with_directory(
    listener: TcpListener,
    limit: Option<usize>,
    directory: Option<Arc<Directory>>,
) -> Result<()> {
    let waiting = Arc::new(Waiting::default());
    let active = Arc::new(AtomicUsize::new(0));
    for connection in listener.incoming().take(limit.unwrap_or(usize::MAX)) {
        let stream = match connection {
            Ok(stream) => stream,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error.into()),
        };
        if active.fetch_add(1, Relaxed) >= MAX_CONNECTIONS {
            active.fetch_sub(1, Relaxed);
            continue;
        }
        let waiting = waiting.clone();
        let active_for_connection = active.clone();
        let directory = directory.clone();
        if thread::Builder::new()
            .spawn(move || {
                let _ = route(stream, &waiting, directory.as_deref());
                active_for_connection.fetch_sub(1, Relaxed);
            })
            .is_err()
        {
            active.fetch_sub(1, Relaxed);
        }
    }
    Ok(())
}

fn route(mut stream: TcpStream, waiting: &Waiting, directory: Option<&Directory>) -> Result<()> {
    stream.set_nodelay(true)?;
    stream.set_write_timeout(Some(HANDSHAKE_TIMEOUT))?;
    let mut header = [0; 5 + ROUTE_LEN];
    let deadline = Instant::now() + HANDSHAKE_TIMEOUT;
    let mut remaining = header.as_mut_slice();
    while !remaining.is_empty() {
        let timeout = deadline.saturating_duration_since(Instant::now());
        ensure!(!timeout.is_zero(), "Relay request timed out.");
        stream.set_read_timeout(Some(timeout))?;
        let count = stream.read(remaining)?;
        ensure!(count != 0, "Incomplete relay request.");
        remaining = &mut remaining[count..];
    }
    ensure!(&header[..4] == MAGIC, "Invalid relay request.");
    let id: Route = header[5..].try_into()?;
    match header[4] {
        DIRECTORY => directory
            .context("The device directory is unavailable.")?
            .serve(stream),
        HOST => wait_for_helper(stream, (false, id), waiting),
        PASSWORD_HOST => {
            let route = directory.and_then(|directory| directory.redeem(id));
            if let Some(route) = route {
                wait_for_helper(stream, (true, route), waiting)
            } else {
                stream
                    .write_all(&[0])
                    .context("Invalid password registration.")
            }
        }
        HELPER | PASSWORD_HELPER => {
            let key = (header[4] == PASSWORD_HELPER, id);
            let sender = waiting.lock().unwrap().get(&key).cloned();
            if let Some(sender) = sender {
                let _ = sender.try_send(stream);
            } else {
                stream.write_all(&[0])?;
            }
            Ok(())
        }
        _ => anyhow::bail!("Invalid relay role."),
    }
}

fn wait_for_helper(mut host: TcpStream, id: RouteKey, waiting: &Waiting) -> Result<()> {
    let (send, receive) = mpsc::sync_channel(1);
    {
        let mut routes = waiting.lock().unwrap();
        match routes.entry(id) {
            Entry::Vacant(entry) => entry.insert(send),
            Entry::Occupied(_) => {
                host.write_all(&[0])?;
                return Ok(());
            }
        };
    }
    let helper = (|| -> Result<TcpStream> {
        host.write_all(&[OK])?;
        host.set_read_timeout(Some(WAIT_POLL))?;
        let started = Instant::now();
        while started.elapsed() < INVITE_LIFETIME {
            match receive.try_recv() {
                Ok(helper) => return Ok(helper),
                Err(mpsc::TryRecvError::Disconnected) => break,
                Err(mpsc::TryRecvError::Empty) => {}
            }
            // A waiting host sends no bytes until the relay confirms the pairing.
            match host.peek(&mut [0]) {
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                    ) => {}
                Err(error) => return Err(error.into()),
                Ok(_) => break,
            }
        }
        anyhow::bail!("Host disconnected or invitation expired.")
    })();
    waiting.lock().unwrap().remove(&id);
    drop(receive);
    let mut helper = helper?;
    host.write_all(&[OK])?;
    helper.write_all(&[OK])?;
    splice(host, helper)
}

fn splice(mut host: TcpStream, mut helper: TcpStream) -> Result<()> {
    for stream in [&host, &helper] {
        stream.set_read_timeout(Some(Duration::from_secs(90)))?;
        stream.set_write_timeout(Some(Duration::from_secs(30)))?;
    }
    let mut from_host = host.try_clone()?;
    let mut to_helper = helper.try_clone()?;
    let upload = thread::Builder::new().spawn(move || {
        let _ = io::copy(&mut from_host, &mut to_helper);
        let _ = from_host.shutdown(Shutdown::Both);
        let _ = to_helper.shutdown(Shutdown::Both);
    })?;
    let _ = io::copy(&mut helper, &mut host);
    let _ = host.shutdown(Shutdown::Both);
    let _ = helper.shutdown(Shutdown::Both);
    let _ = upload.join();
    Ok(())
}

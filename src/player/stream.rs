//! The decoder gets a seekable file. Only the watching process knows its URL
//! and key. The only request it accepts is a byte offset and a short count.

use super::platform::Pipe;
use super::*;
use std::io::{Read, Write};
use std::time::Instant;

const BLOCK: usize = 256 * 1024;

// Stop retrying as soon as the player closes, including in the middle of
// a slow response. A peer sending one header byte at a time can't keep a
// reader thread or the key alive indefinitely.
fn network<T>(
    stop: &mut tokio::sync::oneshot::Receiver<()>,
    request: impl Future<Output = T>,
) -> anyhow::Result<T> {
    crate::runtime::get().block_on(async {
        tokio::select! {
            biased;
            _=stop => bail!("player closed"),
            result=tokio::time::timeout(Duration::from_secs(25),request)=>Ok(result?),
        }
    })
}

pub(super) fn serve(
    mut pipe: Pipe,
    launch: Launch,
    mut stop: tokio::sync::oneshot::Receiver<()>,
) -> anyhow::Result<()> {
    let url = reqwest::Url::parse(&launch.target)?;
    anyhow::ensure!(
        url.scheme() == "http"
            && matches!(url.host(), Some(url::Host::Ipv4(_) | url::Host::Ipv6(_)))
    );
    let key = launch.token.context("missing key")?;
    let runtime = crate::runtime::get();
    let _entered = runtime.enter();
    let mut body = None;
    let mut next = 0;
    let mut length = None;
    let mut bytes = vec![0; BLOCK];
    let mut last = Instant::now();
    let mut window = last;
    let mut reads = 0;
    loop {
        let mut request = [0; 12];
        pipe.read_exact(&mut request)?;
        let from = u64::from_le_bytes(request[..8].try_into()?);
        let count = u32::from_le_bytes(request[8..].try_into()?) as usize;
        if reads < 5 {
            log::warn!("[parent] stream::serve req #{reads}: from={from} count={count}");
        }
        anyhow::ensure!(count <= BLOCK && from <= length.unwrap_or(0));
        // A real stream asks for its length once, then reads blocks.
        anyhow::ensure!((count == 0) == length.is_none());
        if reads == 8192 {
            std::thread::sleep(Duration::from_secs(1).saturating_sub(window.elapsed()));
            window = Instant::now();
            reads = 0;
        }
        reads += 1;
        if from != next {
            body = None;
        }
        let start = Instant::now();
        let n = loop {
            if length == Some(from) {
                break 0;
            }
            if body.is_none() {
                // Limit even a malicious sequence of seeks to 20 requests per second.
                std::thread::sleep(Duration::from_millis(50).saturating_sub(last.elapsed()));
                last = Instant::now();
                log::warn!("[parent] stream::serve HTTP GET {url} bytes={from}-");
                let reply = network(
                    &mut stop,
                    crate::sharing::HTTP
                        .get(url.clone())
                        .bearer_auth(&key)
                        .header("Range", format!("bytes={from}-"))
                        .header("Accept-Encoding", "identity")
                        .send(),
                )?;
                match &reply {
                    Ok(r) => log::warn!(
                        "[parent] stream::serve HTTP reply status={} len={:?}",
                        r.status(),
                        r.content_length()
                    ),
                    Err(e) => log::warn!("[parent] stream::serve HTTP err: {e:#}"),
                }
                if let Ok(reply) = reply {
                    anyhow::ensure!(reply.status() == 206);
                    let size = reply.content_length().context("no length")?;
                    let end = from
                        .checked_add(size)
                        .filter(|n| *n > 0 && *n <= i64::MAX as u64)
                        .context("bad length")?;
                    anyhow::ensure!(
                        length.is_none_or(|n| n == end)
                            && reply.headers().get("Content-Range").is_some_and(
                                |v| v == format!("bytes {from}-{}/{end}", end - 1).as_str()
                            )
                    );
                    length = Some(end);
                    body = Some((reply, Vec::new(), 0usize));
                }
            }
            if let Some((reply, chunk, cursor)) = body.as_mut() {
                if count == 0 {
                    break 0;
                }
                if *cursor == chunk.len() {
                    chunk.clear();
                    *cursor = 0;
                    if let Ok(Some(data)) = network(&mut stop, reply.chunk())? {
                        chunk.extend_from_slice(&data);
                    }
                }
                if !chunk.is_empty() {
                    let n = count.min(chunk.len() - *cursor);
                    bytes[..n].copy_from_slice(&chunk[*cursor..*cursor + n]);
                    *cursor += n;
                    break n;
                }
                body = None;
            }
            anyhow::ensure!(start.elapsed() < Duration::from_secs(45));
            std::thread::sleep(Duration::from_millis(500));
        };
        next = from + n as u64;
        pipe.write_all(&length.unwrap().to_le_bytes())?;
        pipe.write_all(&(n as u32).to_le_bytes())?;
        pipe.write_all(&bytes[..n])?;
    }
}

#[repr(C)]
struct Info {
    cookie: Mpv,
    read: unsafe extern "C" fn(Mpv, *mut u8, u64) -> i64,
    seek: unsafe extern "C" fn(Mpv, i64) -> i64,
    size: unsafe extern "C" fn(Mpv) -> i64,
    close: unsafe extern "C" fn(Mpv),
    cancel: Mpv,
}

struct File {
    pipe: Pipe,
    pos: i64,
    length: i64,
}

impl File {
    fn fetch(&mut self, buf: &mut [u8]) -> std::io::Result<i64> {
        let mut request = [0; 12];
        request[..8].copy_from_slice(&self.pos.to_le_bytes());
        request[8..].copy_from_slice(&(buf.len() as u32).to_le_bytes());
        self.pipe.write_all(&request)?;
        let mut response = [0; 12];
        self.pipe.read_exact(&mut response)?;
        self.length = i64::from_le_bytes(response[..8].try_into().unwrap());
        let n = u32::from_le_bytes(response[8..].try_into().unwrap()) as usize;
        self.pipe.read_exact(&mut buf[..n])?;
        self.pos += n as i64;
        Ok(n as i64)
    }
}

// SAFETY: mpv calls these serially for one stream, from open to close.
// Only the first open gets the channel.
unsafe extern "C" fn open(data: Mpv, _uri: *mut c_char, out: *mut Info) -> c_int {
    platform::diag("stream::open called");
    let Some(pipe) = unsafe { &*data.cast::<Mutex<Option<Pipe>>>() }
        .lock()
        .unwrap()
        .take()
    else {
        platform::diag("stream::open: no pipe");
        return ERROR_LOADING_FAILED;
    };
    let mut file = Box::new(File {
        pipe,
        pos: 0,
        length: 0,
    });
    if let Err(err) = file.fetch(&mut []) {
        platform::diag(&format!("stream::open: initial fetch err: {err}"));
        return ERROR_LOADING_FAILED;
    }
    platform::diag(&format!("stream::open: ok length={}", file.length));
    unsafe {
        out.write(Info {
            cookie: Box::into_raw(file).cast(),
            read,
            seek,
            size,
            close,
            cancel: std::ptr::null_mut(),
        })
    };
    0
}
unsafe extern "C" fn read(cookie: Mpv, buf: *mut u8, n: u64) -> i64 {
    if n == 0 {
        return 0;
    }
    let file = unsafe { &mut *cookie.cast::<File>() };
    file.fetch(unsafe { std::slice::from_raw_parts_mut(buf, (n as usize).min(BLOCK)) })
        .unwrap_or(-1)
}
unsafe extern "C" fn seek(cookie: Mpv, offset: i64) -> i64 {
    let file = unsafe { &mut *cookie.cast::<File>() };
    if !(0..=file.length).contains(&offset) {
        return -1;
    }
    file.pos = offset;
    offset
}
unsafe extern "C" fn size(cookie: Mpv) -> i64 {
    unsafe { (*cookie.cast::<File>()).length }
}
unsafe extern "C" fn close(cookie: Mpv) {
    drop(unsafe { Box::from_raw(cookie.cast::<File>()) });
}

pub(super) unsafe fn register(api: &Api, mpv: Mpv, pipe: Pipe) -> anyhow::Result<()> {
    type Add = unsafe extern "C" fn(
        Mpv,
        *const c_char,
        Mpv,
        unsafe extern "C" fn(Mpv, *mut c_char, *mut Info) -> c_int,
    ) -> c_int;
    // The worker exits with its one mpv instance.
    let data = Box::into_raw(Box::new(Mutex::new(Some(pipe))));
    let add = unsafe { api._library.get::<Add>(b"mpv_stream_cb_add_ro\0")? };
    anyhow::ensure!(unsafe { add(mpv, c"rlex".as_ptr(), data.cast(), open) } >= 0);
    Ok(())
}

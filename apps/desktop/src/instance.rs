//! One Rlex per data folder. Two would each save over the other's settings and
//! history, and only one could share the library. Opening Rlex again brings
//! the window that's already open to the front instead.

use std::fs::{File, TryLockError};
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::Context as _;

const LOCK_FILE: &str = "instance.lock";
/// Where the open Rlex listens for others, on this computer only. Not in the
/// lock file: Windows lets nobody else read a locked file.
const PORT_FILE: &str = "instance.port";
const ANSWER: &[u8] = b"rlex\n";
/// The open Rlex may itself have just started.
const ANSWER_WITHIN: Duration = Duration::from_secs(5);

/// Being the one Rlex open on a data folder, until this is dropped.
pub struct Instance {
    others: TcpListener,
    _lock: File,
}

pub enum Claim {
    Ours(Instance),
    /// Another Rlex has the folder; `answered` when its window is coming to
    /// the front.
    Taken {
        answered: bool,
    },
}

/// Claims `dir`, or hands `activation`, the desktop's token that lets a window
/// take the focus, to the Rlex that has it.
pub fn claim(dir: &Path, activation: &str) -> anyhow::Result<Claim> {
    std::fs::create_dir_all(dir)?;
    let lock = File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join(LOCK_FILE))?;
    let deadline = Instant::now() + ANSWER_WITHIN;
    loop {
        match lock.try_lock() {
            Ok(()) => break,
            Err(TryLockError::WouldBlock) => {}
            Err(TryLockError::Error(err)) => return Err(err.into()),
        }
        let answered = ask_to_open(dir, activation).is_ok();
        if answered || Instant::now() >= deadline {
            return Ok(Claim::Taken { answered });
        }
        // It may be on its way out, which takes a moment with a video playing.
        std::thread::sleep(Duration::from_millis(100));
    }
    let others = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let port = others.local_addr()?.port();
    std::fs::write(dir.join(PORT_FILE), port.to_string())?;
    Ok(Claim::Ours(Instance {
        others,
        _lock: lock,
    }))
}

fn ask_to_open(dir: &Path, activation: &str) -> anyhow::Result<()> {
    let port: u16 = std::fs::read_to_string(dir.join(PORT_FILE))?.parse()?;
    let mut open = TcpStream::connect((Ipv4Addr::LOCALHOST, port))?;
    open.set_read_timeout(Some(Duration::from_secs(1)))?;
    writeln!(open, "{activation}")?;
    let mut answer = [0; ANSWER.len()];
    open.read_exact(&mut answer)?;
    anyhow::ensure!(answer == ANSWER, "port {port} isn't Rlex's");
    Ok(())
}

impl Instance {
    /// Calls `open`, on another thread, with the activation token of each
    /// launch that found this one.
    pub fn on_open(&self, open: impl Fn(String) + Send + 'static) -> anyhow::Result<()> {
        let others = self.others.try_clone()?;
        std::thread::Builder::new()
            .name("rlex-instance".into())
            .spawn(move || {
                for other in others.incoming().flatten() {
                    match hear(other) {
                        Ok(activation) => open(activation),
                        Err(err) => log::warn!("another launch: {err:#}"),
                    }
                }
            })
            .context("couldn't listen for other launches")?;
        Ok(())
    }
}

fn hear(mut other: TcpStream) -> anyhow::Result<String> {
    other.set_read_timeout(Some(Duration::from_secs(1)))?;
    let mut line = String::new();
    BufReader::new((&other).take(4096)).read_line(&mut line)?;
    other.write_all(ANSWER)?;
    Ok(line.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn a_second_launch_reaches_the_first_and_the_folder_frees_up_after() {
        let dir = std::env::temp_dir().join(format!("rlex-instance-{:x}", rand::random::<u64>()));
        let other_dir = dir.join("other");
        let Claim::Ours(first) = claim(&dir, "").unwrap() else {
            panic!("a new folder is free");
        };
        let (tell, opened) = mpsc::channel();
        first
            .on_open(move |token| tell.send(token).unwrap())
            .unwrap();

        assert!(matches!(
            claim(&dir, "token-1").unwrap(),
            Claim::Taken { answered: true }
        ));
        assert_eq!(
            opened.recv_timeout(Duration::from_secs(5)).unwrap(),
            "token-1"
        );

        let other = claim(&other_dir, "token-2").unwrap();
        assert!(matches!(other, Claim::Ours(_)), "another folder is free");
        assert!(opened.try_recv().is_err());

        drop(first);
        assert!(matches!(claim(&dir, "").unwrap(), Claim::Ours(_)));
        drop(other);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_launch_takes_over_from_one_thats_quitting() {
        let dir = std::env::temp_dir().join(format!("rlex-instance-{:x}", rand::random::<u64>()));
        let Claim::Ours(quitting) = claim(&dir, "").unwrap() else {
            panic!("a new folder is free");
        };
        // It stopped answering, and lets go of the folder a little later.
        let Instance { others, _lock } = quitting;
        drop(others);
        let gone = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            drop(_lock);
        });
        assert!(matches!(claim(&dir, "").unwrap(), Claim::Ours(_)));
        gone.join().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

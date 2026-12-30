//! One capability-free AppContainer per video, with a one-process job.
//! It runs the installed Rlex and its two DLLs, which sandboxed apps may read
//! but not change, and can write to one bounded audio named pipe.
//! Never give it anything else in the installation or profile.

use std::ffi::{OsStr, c_void};
#[cfg(test)]
use std::fs;
use std::fs::File;
use std::io;
use std::os::windows::{
    ffi::OsStrExt,
    io::{AsRawHandle, FromRawHandle, OwnedHandle},
    process::CommandExt,
};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr::{addr_of, null, null_mut};
use std::sync::{
    Arc, Once,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

use super::remote::CAPACITY;
use anyhow::{Context as _, ensure};
use windows_sys::Win32::{
    Foundation::*,
    Media::Audio::{
        CALLBACK_EVENT, HWAVEOUT, WAVE_FORMAT_PCM, WAVEFORMATEX, WAVEHDR, WHDR_DONE, waveOutClose,
        waveOutOpen, waveOutPrepareHeader, waveOutReset, waveOutUnprepareHeader, waveOutWrite,
    },
    Security::{
        Authorization::{
            ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
            SDDL_REVISION_1,
        },
        Isolation::{CreateAppContainerProfile, DeleteAppContainerProfile},
        *,
    },
    Storage::FileSystem::*,
    System::{
        Diagnostics::Debug::ReadProcessMemory, IO::*, JobObjects::*, Memory::*, Pipes::*,
        Threading::*,
    },
};

pub(super) type Pipe = File;

fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain([0]).collect()
}

fn check(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

// SAFETY: callers transfer ownership of a newly created kernel handle.
unsafe fn owned(handle: HANDLE) -> io::Result<OwnedHandle> {
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

fn create_event(manual_reset: bool) -> io::Result<OwnedHandle> {
    // SAFETY: creates an unnamed event owned by this process.
    unsafe { owned(CreateEventW(null(), i32::from(manual_reset), 0, null())) }
}

fn sid_string(sid: PSID) -> io::Result<String> {
    let mut raw = null_mut();
    // SAFETY: ConvertSidToStringSidW returns a NUL-terminated wide string freed with LocalFree.
    unsafe {
        check(ConvertSidToStringSidW(sid, &mut raw))?;
        let mut len = 0;
        while *raw.add(len) != 0 {
            len += 1;
        }
        let text = String::from_utf16_lossy(std::slice::from_raw_parts(raw, len));
        LocalFree(raw.cast());
        Ok(text)
    }
}

fn current_user_sid() -> io::Result<String> {
    // SAFETY: queries the current process token for its user SID.
    unsafe {
        let mut token = null_mut();
        check(OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_QUERY,
            &mut token,
        ))?;
        let token = owned(token)?;
        let mut needed = 0u32;
        GetTokenInformation(token.as_raw_handle(), TokenUser, null_mut(), 0, &mut needed);
        if needed == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut buf = vec![0usize; (needed as usize).div_ceil(size_of::<usize>())];
        check(GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            buf.as_mut_ptr().cast(),
            needed,
            &mut needed,
        ))?;
        let user = &*(buf.as_ptr().cast::<TOKEN_USER>());
        sid_string(user.User.Sid)
    }
}

fn pair() -> io::Result<(Pipe, Pipe)> {
    let name = format!(r"\\.\pipe\rlex-{:032x}", rand::random::<u128>());
    // SAFETY: the name is terminated, and there is one local instance.
    // Only the client end goes to the worker. Both ends are open before
    // the decoder starts, so it doesn't need permission to open pipes.
    let server = unsafe {
        owned(CreateNamedPipeW(
            wide(&name).as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_REJECT_REMOTE_CLIENTS,
            1,
            65536,
            65536,
            0,
            null(),
        ))?
    };
    let client = File::options().read(true).write(true).open(name)?;
    Ok((server.into(), client))
}

/// Creates a bounded, one-way (worker -> parent) named pipe whose security
/// descriptor grants write access only to `sid` (at Low integrity for the
/// LPAC AppContainer) and full access to the current user.

mod audio;
mod launch;

pub(super) use audio::Audio;
pub(super) use launch::{Frame, Session, inside, pixels, spawn};

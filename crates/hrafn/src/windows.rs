//! Win32 pieces: named pipes only this user can use, and the parent process chain.
//!
//! Named pipes share one machine-wide namespace, so the pipe is guarded on both
//! sides: the host creates it with an access list that admits only its own user,
//! and the CLI checks that whoever serves the pipe runs as that same user before it
//! sends anything (another account could otherwise create the name first).

use std::ffi::{OsStr, c_void};
use std::fs::File;
use std::io::{self, Read, Write};
use std::mem::ManuallyDrop;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::Path;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED,
    GetLastError, HANDLE, INVALID_HANDLE_VALUE, LocalFree, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{GetLengthSid, GetTokenInformation, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX, ReadFile,
    SECURITY_IDENTIFICATION, WriteFile,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, GetOverlappedResultEx, OVERLAPPED};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeServerProcessId, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, GetCurrentProcessId, OpenProcess, OpenProcessToken, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};

fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(Some(0)).collect()
}

/// A handle closed when dropped.
struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            unsafe { CloseHandle(self.0) };
        }
    }
}

impl Handle {
    fn into_file(self) -> File {
        let raw = ManuallyDrop::new(self).0;
        unsafe { File::from_raw_handle(raw) }
    }
}

/// The user (SID bytes) a process runs as. `process` needs query rights.
fn process_user(process: HANDLE) -> io::Result<Vec<u8>> {
    let mut token = std::ptr::null_mut();
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let token = Handle(token);
    let mut len = 0u32;
    unsafe { GetTokenInformation(token.0, TokenUser, std::ptr::null_mut(), 0, &mut len) };
    // u64 storage keeps TOKEN_USER's pointer field aligned.
    let mut buf = vec![0u64; (len as usize).div_ceil(8).max(1)];
    if unsafe { GetTokenInformation(token.0, TokenUser, buf.as_mut_ptr().cast::<c_void>(), len, &mut len) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let user = unsafe { &*buf.as_ptr().cast::<TOKEN_USER>() };
    let sid = user.User.Sid;
    let n = unsafe { GetLengthSid(sid) } as usize;
    Ok(unsafe { std::slice::from_raw_parts(sid.cast::<u8>(), n) }.to_vec())
}

fn current_user() -> io::Result<Vec<u8>> {
    process_user(unsafe { GetCurrentProcess() })
}

pub(crate) fn current_user_sid() -> io::Result<String> {
    sid_string(&current_user()?)
}

/// "S-1-5-21-..." for SID bytes.
fn sid_string(sid: &[u8]) -> io::Result<String> {
    let mut out = std::ptr::null_mut();
    if unsafe { ConvertSidToStringSidW(sid.as_ptr() as *mut c_void, &mut out) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let len = (0..).take_while(|&i| unsafe { *out.add(i) } != 0).count();
    let s = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(out, len) });
    unsafe { LocalFree(out.cast()) };
    Ok(s)
}

/// A security descriptor from LocalAlloc, freed when dropped.
struct Descriptor(*mut c_void);

impl Drop for Descriptor {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { LocalFree(self.0) };
        }
    }
}

/// An access list admitting only `sid`.
fn only_user(sid: &[u8]) -> io::Result<Descriptor> {
    let sddl = wide(OsStr::new(&format!("D:P(A;;GA;;;{})", sid_string(sid)?)));
    let mut sd = std::ptr::null_mut();
    if unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), SDDL_REVISION_1, &mut sd, std::ptr::null_mut()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(Descriptor(sd))
}

/// The host side of a named pipe. One instance always waits for the next client,
/// so a CLI never finds the pipe missing between two connections.
pub struct PipeServer {
    name: Vec<u16>,
    descriptor: Descriptor,
    next: Handle,
}

// SAFETY: pipe handles and the LocalAlloc'd descriptor belong to the process, not
// to a thread; PipeServer owns them exclusively and has no shared state.
unsafe impl Send for PipeServer {}

impl PipeServer {
    pub fn bind(endpoint: &Path) -> io::Result<Self> {
        let descriptor = only_user(&current_user()?)?;
        let name = wide(endpoint.as_os_str());
        let mut server = Self { name, descriptor, next: Handle(std::ptr::null_mut()) };
        // Claim the name. If it already exists, an older host of ours still runs (a
        // second browser profile): join it. Another user's pipe refuses us here,
        // because its access list admits only that user.
        server.next = match server.instance(true) {
            Ok(h) => h,
            Err(_) => server.instance(false)?,
        };
        Ok(server)
    }

    fn instance(&self, first: bool) -> io::Result<Handle> {
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.descriptor.0,
            bInheritHandle: 0,
        };
        let open_mode = PIPE_ACCESS_DUPLEX | if first { FILE_FLAG_FIRST_PIPE_INSTANCE } else { 0 };
        let h = unsafe {
            CreateNamedPipeW(
                self.name.as_ptr(),
                open_mode,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_UNLIMITED_INSTANCES,
                64 * 1024,
                64 * 1024,
                0,
                &attributes,
            )
        };
        if h == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        Ok(Handle(h))
    }

    pub fn accept(&mut self) -> io::Result<File> {
        let connected = unsafe { ConnectNamedPipe(self.next.0, std::ptr::null_mut()) } != 0
            || unsafe { GetLastError() } == ERROR_PIPE_CONNECTED;
        if !connected {
            let error = io::Error::last_os_error();
            // Never wait on a broken instance again.
            self.next = self.instance(false)?;
            return Err(error);
        }
        let fresh = self.instance(false)?;
        Ok(std::mem::replace(&mut self.next, fresh).into_file())
    }
}

/// Share one retry budget across endpoints so a busy browser cannot delay a ready one.
pub fn connect_pipes(endpoints: &[impl AsRef<Path>], wait: Duration) -> io::Result<PipeClient> {
    let deadline = Instant::now() + wait;
    loop {
        let mut error = io::Error::from(io::ErrorKind::NotFound);
        let mut busy = false;
        for endpoint in endpoints {
            match connect_pipe(endpoint.as_ref()) {
                Ok(client) => return Ok(client),
                Err(next) => {
                    busy |= next.raw_os_error() == Some(ERROR_PIPE_BUSY as i32);
                    error = next;
                }
            }
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if !busy || remaining.is_zero() {
            return Err(error);
        }
        std::thread::sleep(remaining.min(Duration::from_millis(10)));
        if Instant::now() >= deadline {
            return Err(error);
        }
    }
}

/// Open the host's pipe, and refuse it unless the host runs as this user.
fn connect_pipe(endpoint: &Path) -> io::Result<PipeClient> {
    let pipe = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(FILE_FLAG_OVERLAPPED)
        // The host may identify us, never act as us.
        .security_qos_flags(SECURITY_IDENTIFICATION)
        .open(endpoint)?;
    let mut pid = 0u32;
    if unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut pid) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let server = Handle(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) });
    if server.0.is_null() {
        return Err(io::Error::last_os_error());
    }
    if process_user(server.0)? != current_user()? {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "the Hrafn pipe is served by another user"));
    }
    let event = Handle(unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) });
    if event.0.is_null() {
        return Err(io::Error::last_os_error());
    }
    Ok(PipeClient { pipe, event: event.into_file(), deadline: None })
}

pub struct PipeClient {
    pipe: File,
    event: File,
    deadline: Option<Instant>,
}

impl PipeClient {
    pub fn set_timeout(&mut self, timeout: Duration) {
        self.deadline = Some(Instant::now() + timeout);
    }

    fn transfer(
        &mut self,
        start: impl FnOnce(HANDLE, &mut u32, &mut OVERLAPPED) -> i32,
    ) -> io::Result<usize> {
        let timeout = match self.deadline {
            Some(deadline) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                remaining.as_millis().clamp(1, u128::from(u32::MAX - 1)) as u32
            }
            None => u32::MAX,
        };
        let pipe = self.pipe.as_raw_handle();
        let mut operation = OVERLAPPED { hEvent: self.event.as_raw_handle(), ..Default::default() };
        let mut transferred = 0;
        if start(pipe, &mut transferred, &mut operation) != 0 {
            return Ok(transferred as usize);
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(ERROR_IO_PENDING as i32) {
            return Err(error);
        }
        if unsafe { GetOverlappedResultEx(pipe, &operation, &mut transferred, timeout, 0) } != 0 {
            return Ok(transferred as usize);
        }
        let error = io::Error::last_os_error();
        // Keep the buffer and OVERLAPPED alive until the kernel has finished with them.
        unsafe {
            CancelIoEx(pipe, &operation);
            GetOverlappedResult(pipe, &operation, &mut transferred, 1);
        }
        if error.raw_os_error() == Some(WAIT_TIMEOUT as i32) {
            return Err(io::ErrorKind::TimedOut.into());
        }
        Err(error)
    }
}

impl Read for PipeClient {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let length = buffer.len().min(u32::MAX as usize) as u32;
        match self.transfer(|pipe, transferred, operation| unsafe {
            ReadFile(pipe, buffer.as_mut_ptr(), length, transferred, operation)
        }) {
            Err(error) if error.raw_os_error() == Some(ERROR_BROKEN_PIPE as i32) => Ok(0),
            result => result,
        }
    }
}

impl Write for PipeClient {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        let length = buffer.len().min(u32::MAX as usize) as u32;
        self.transfer(|pipe, transferred, operation| unsafe {
            WriteFile(pipe, buffer.as_ptr(), length, transferred, operation)
        })
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Program paths of up to `levels` parent processes, nearest first.
pub fn ancestor_programs(levels: usize) -> Vec<String> {
    let snapshot = Handle(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) });
    if snapshot.0 == INVALID_HANDLE_VALUE {
        return Vec::new();
    }
    let mut parents = std::collections::HashMap::new();
    let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
    let mut more = unsafe { Process32FirstW(snapshot.0, &mut entry) } != 0;
    while more {
        parents.insert(entry.th32ProcessID, entry.th32ParentProcessID);
        more = unsafe { Process32NextW(snapshot.0, &mut entry) } != 0;
    }
    let mut out = Vec::new();
    let mut pid = unsafe { GetCurrentProcessId() };
    for _ in 0..levels {
        let Some(&parent) = parents.get(&pid).filter(|p| **p != 0 && **p != pid) else { break };
        if let Some(path) = program_path(parent) {
            out.push(path);
        }
        pid = parent;
    }
    out
}

fn program_path(pid: u32) -> Option<String> {
    let process = Handle(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) });
    if process.0.is_null() {
        return None;
    }
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    if unsafe { QueryFullProcessImageNameW(process.0, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len) } == 0 {
        return None;
    }
    Some(String::from_utf16_lossy(&buf[..len as usize]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn endpoint(label: &str) -> PathBuf {
        PathBuf::from(format!(r"\\.\pipe\hrafn-test-{}-{label}", std::process::id()))
    }

    #[test]
    fn a_busy_pipe_does_not_delay_a_ready_browser() {
        let busy = endpoint("busy");
        let ready = endpoint("ready");
        let _busy_server = PipeServer::bind(&busy).unwrap();
        let _busy_client = connect_pipe(&busy).unwrap();
        let mut ready_server = PipeServer::bind(&ready).unwrap();

        let started = Instant::now();
        let mut client = connect_pipes(&[busy, ready], Duration::from_secs(2)).unwrap();
        assert!(started.elapsed() < Duration::from_secs(1));
        let mut server = ready_server.accept().unwrap();
        server.write_all(b"ready").unwrap();
        let mut reply = [0; 5];
        client.set_timeout(Duration::from_secs(1));
        client.read_exact(&mut reply).unwrap();
        assert_eq!(&reply, b"ready");
    }

    #[test]
    fn pipe_read_timeout_cancels_the_pending_operation() {
        let path = endpoint("read-timeout");
        let mut listener = PipeServer::bind(&path).unwrap();
        let mut client = connect_pipe(&path).unwrap();
        let mut server = listener.accept().unwrap();
        let mut reply = [0; 1];

        client.set_timeout(Duration::from_millis(80));
        assert_eq!(client.read(&mut reply).unwrap_err().kind(), io::ErrorKind::TimedOut);

        server.write_all(b"x").unwrap();
        client.set_timeout(Duration::from_secs(1));
        client.read_exact(&mut reply).unwrap();
        assert_eq!(&reply, b"x");
    }

    #[test]
    fn pipe_write_times_out_when_the_host_stops_reading() {
        let path = endpoint("write-timeout");
        let mut listener = PipeServer::bind(&path).unwrap();
        let mut client = connect_pipe(&path).unwrap();
        let _server = listener.accept().unwrap();

        client.set_timeout(Duration::from_millis(80));
        assert_eq!(
            client.write_all(&vec![0; 4 * 1024 * 1024]).unwrap_err().kind(),
            io::ErrorKind::TimedOut,
        );
    }
}

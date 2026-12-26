//! 命名管道：Windows 上的 docker 连的是它。按消息传，零长的消息当作一头说完了，docker 靠它只关写的那一半；也按消息读，
//! 零长的才不会和前面的并成一次读掉。

use std::{
    ffi::c_void,
    io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr,
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
};

use windows_sys::Win32::{
    Foundation::{
        ERROR_BROKEN_PIPE, ERROR_FILE_NOT_FOUND, ERROR_IO_PENDING, ERROR_MORE_DATA, ERROR_NO_DATA,
        ERROR_PIPE_CONNECTED, ERROR_PIPE_NOT_CONNECTED, HANDLE, INVALID_HANDLE_VALUE, LocalFree,
    },
    Security::{
        Authorization::{
            ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
        },
        GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser,
    },
    Storage::FileSystem::{
        FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX, ReadFile, WriteFile,
    },
    System::{
        IO::{GetOverlappedResult, OVERLAPPED},
        Pipes::{
            ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_MESSAGE, PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_TYPE_MESSAGE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT, WaitNamedPipeW,
        },
        Threading::{CreateEventW, GetCurrentProcess, OpenProcessToken},
    },
};

use crate::splice::Duplex;

/// 一个方向上的缓冲。
const BUFFER: u32 = 256 << 10;

/// 一次读写最多多少字节。
const MOST: usize = 1 << 20;

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// `name`（不带前缀）这个管道的完整路径。
fn path(name: &str) -> Vec<u16> {
    wide(&format!(r"\\.\pipe\{name}"))
}

/// 在一个管道上等连接，只让当前用户的程序连，别的电脑连不了。
pub struct PipeListener {
    path: Vec<u16>,
    security: Security,
    /// 等着下一个来连的，总先备好一个，来连的才不会找不到这个管道。
    next: Mutex<Option<OwnedHandle>>,
}

impl PipeListener {
    /// 占住 `name` 这个管道；已经有别的程序占着时报错。
    pub fn bind(name: &str) -> io::Result<Self> {
        let (path, security) = (path(name), Security::only_user()?);
        let first = create(&path, &security, FILE_FLAG_FIRST_PIPE_INSTANCE)?;
        Ok(Self { path, security, next: Mutex::new(Some(first)) })
    }

    /// 等下一条连接。
    pub fn accept(&self) -> io::Result<Pipe> {
        let mut next = self.next.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            let handle = match next.take() {
                Some(handle) => handle,
                None => create(&self.path, &self.security, 0)?,
            };
            // SAFETY: 句柄开着，`overlapped` 由 `wait` 担保活到办完。
            let connected =
                wait(&handle, |overlapped, _| unsafe { ConnectNamedPipe(handle.as_raw_handle(), overlapped) });
            match connected {
                Ok(_) => {}
                Err(err) if is(&err, ERROR_PIPE_CONNECTED) => {}
                Err(err) if is(&err, ERROR_NO_DATA) => {
                    // 来连的已经走了，这个还能接着用。
                    // SAFETY: 句柄开着。
                    unsafe { DisconnectNamedPipe(handle.as_raw_handle()) };
                    *next = Some(handle);
                    continue;
                }
                Err(err) => return Err(err),
            }
            *next = create(&self.path, &self.security, 0).ok();
            return Ok(Pipe { handle, finished: AtomicBool::new(false) });
        }
    }

    /// 有没有程序在听 `name` 这个管道，不去连它。
    pub fn exists(name: &str) -> bool {
        // SAFETY: 路径以 0 结尾，活到调用之后。
        let ready = unsafe { WaitNamedPipeW(path(name).as_ptr(), 1) } != 0;
        ready || !is(&io::Error::last_os_error(), ERROR_FILE_NOT_FOUND)
    }
}

fn create(path: &[u16], security: &Security, more: u32) -> io::Result<OwnedHandle> {
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: security.0,
        bInheritHandle: 0,
    };
    // SAFETY: 路径以 0 结尾，安全属性活到调用之后。
    let handle = unsafe {
        CreateNamedPipeW(
            path.as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | more,
            PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_UNLIMITED_INSTANCES,
            BUFFER,
            BUFFER,
            0,
            &attributes,
        )
    };
    owned(handle)
}

fn owned(handle: HANDLE) -> io::Result<OwnedHandle> {
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: 句柄刚建好，归这里。
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

fn is(err: &io::Error, code: u32) -> bool {
    err.raw_os_error() == Some(code as i32)
}

/// 在 `handle` 上办一件 overlapped 的事，等它办完，返回传了多少字节。读和写各等各的事件，互不堵着。
fn wait(handle: &OwnedHandle, start: impl FnOnce(*mut OVERLAPPED, *mut u32) -> i32) -> io::Result<usize> {
    // SAFETY: 不要安全属性和名字；手动复位，开始时没有信号。
    let event = owned(unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) })?;
    let mut overlapped = OVERLAPPED { hEvent: event.as_raw_handle(), ..Default::default() };
    let mut count = 0;
    if start(&mut overlapped, &mut count) == 0 {
        let err = io::Error::last_os_error();
        if !is(&err, ERROR_IO_PENDING) {
            return Err(err);
        }
    }
    // SAFETY: 事情办完才返回，`overlapped` 和事件都活到那时。
    if unsafe { GetOverlappedResult(handle.as_raw_handle(), &overlapped, &mut count, 1) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(count as usize)
}

/// 一条连上了的管道。
pub struct Pipe {
    handle: OwnedHandle,
    /// 对面说完了，不会再有。
    finished: AtomicBool,
}

impl Pipe {
    fn write(&self, data: &[u8]) -> io::Result<usize> {
        // SAFETY: 句柄开着，`data` 活到写完，长度不超过它的。
        wait(&self.handle, |overlapped, count| unsafe {
            WriteFile(self.handle.as_raw_handle(), data.as_ptr(), data.len() as u32, count, overlapped)
        })
    }
}

impl Duplex for Pipe {
    fn read(&self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.finished.load(Ordering::Relaxed) || buffer.is_empty() {
            return Ok(0);
        }
        let len = buffer.len().min(MOST) as u32;
        // SAFETY: 句柄开着，`buffer` 活到读完，长度不超过它的。
        let read = wait(&self.handle, |overlapped, count| unsafe {
            ReadFile(self.handle.as_raw_handle(), buffer.as_mut_ptr(), len, count, overlapped)
        });
        let read = match read {
            Err(err) if is(&err, ERROR_BROKEN_PIPE) || is(&err, ERROR_PIPE_NOT_CONNECTED) => 0,
            // 一条消息没读完，剩下的下次读。
            Err(err) if is(&err, ERROR_MORE_DATA) => len as usize,
            read => read?,
        };
        if read == 0 {
            self.finished.store(true, Ordering::Relaxed);
        }
        Ok(read)
    }

    fn write_all(&self, mut data: &[u8]) -> io::Result<()> {
        while !data.is_empty() {
            let written = self.write(&data[..data.len().min(MOST)])?;
            data = &data[written..];
        }
        Ok(())
    }

    fn finish_writing(&self) {
        let _ = self.write(&[]);
    }
}

/// 一份安全描述符，系统分的内存。
struct Security(PSECURITY_DESCRIPTOR);

// SAFETY: 建好以后只读。
unsafe impl Send for Security {}
// SAFETY: 同上。
unsafe impl Sync for Security {}

impl Security {
    /// 只有当前用户和系统能用。
    fn only_user() -> io::Result<Self> {
        let sddl = wide(&format!("D:P(A;;GA;;;{})(A;;GA;;;SY)", user_sid()?));
        let mut descriptor = ptr::null_mut();
        // SAFETY: 文字以 0 结尾；成功时 `descriptor` 是系统分的，由 `Drop` 放掉。
        let made = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                ptr::null_mut(),
            )
        };
        if made == 0 { Err(io::Error::last_os_error()) } else { Ok(Self(descriptor)) }
    }
}

impl Drop for Security {
    fn drop(&mut self) {
        // SAFETY: 系统用 `LocalAlloc` 分的，只放这一次。
        unsafe { LocalFree(self.0) };
    }
}

/// 当前用户的 SID，写成文字。
fn user_sid() -> io::Result<String> {
    let mut token = ptr::null_mut();
    // SAFETY: 当前进程的句柄一直有效，输出指向本地变量。
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let token = owned(token)?;
    // `TOKEN_USER` 后面跟着 SID，最长也不到这么多；按指针对齐。
    let mut buffer = [0_usize; 32];
    let mut len = 0;
    let mut text = ptr::null_mut();
    // SAFETY: 缓冲的长度如实传入；查到了时开头就是一个 `TOKEN_USER`，里面的指针指在缓冲里。
    let known = unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            buffer.as_mut_ptr().cast::<c_void>(),
            size_of_val(&buffer) as u32,
            &mut len,
        ) != 0
            && ConvertSidToStringSidW((*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid, &mut text) != 0
    };
    if !known {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `text` 是系统分的、以 0 结尾的文字，读完就放掉。
    unsafe {
        let len = (0..).take_while(|&index| *text.add(index) != 0).count();
        let sid = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
        LocalFree(text.cast());
        Ok(sid)
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs::File,
        io::{Read, Write},
        thread,
    };

    use super::*;

    fn listener(what: &str) -> (PipeListener, String) {
        let name = format!("runode-test-{what}-{}", std::process::id());
        (PipeListener::bind(&name).unwrap(), name)
    }

    fn connect(name: &str) -> File {
        File::options().read(true).write(true).open(format!(r"\\.\pipe\{name}")).unwrap()
    }

    /// 从 `pipe` 一直读到对面说完。
    fn read_to_end(pipe: &Pipe) -> Vec<u8> {
        let (mut all, mut buffer) = (Vec::new(), [0; 1000]);
        loop {
            match pipe.read(&mut buffer).unwrap() {
                0 => return all,
                len => all.extend(&buffer[..len]),
            }
        }
    }

    #[test]
    fn a_client_can_stop_talking_and_still_listen() {
        let (listener, name) = listener("half");
        let data: Vec<u8> = (0..700_000_u32).map(|index| index as u8).collect();
        let client = {
            let data = data.clone();
            thread::spawn(move || {
                let mut pipe = connect(&name);
                pipe.write_all(&data).unwrap();
                // 零长的消息：说完了。
                assert_eq!(pipe.write(&[]).unwrap(), 0);
                let mut answer = [0; 6];
                pipe.read_exact(&mut answer).unwrap();
                assert_eq!(&answer, b"answer");
                // 对面也说完了。
                assert_eq!(pipe.read(&mut answer).unwrap(), 0);
            })
        };
        let pipe = listener.accept().unwrap();
        assert_eq!(read_to_end(&pipe), data);
        pipe.write_all(b"answer").unwrap();
        pipe.finish_writing();
        client.join().unwrap();
    }

    /// 一边等着读时另一边照样能写。
    #[test]
    fn reading_does_not_hold_up_writing() {
        let (listener, name) = listener("both");
        let client = thread::spawn(move || {
            let mut pipe = connect(&name);
            let mut heard = [0; 5];
            pipe.read_exact(&mut heard).unwrap();
            pipe.write_all(&heard).unwrap();
        });
        let pipe = listener.accept().unwrap();
        thread::scope(|scope| {
            let read = scope.spawn(|| read_to_end(&pipe));
            thread::sleep(std::time::Duration::from_millis(100));
            pipe.write_all(b"hello").unwrap();
            assert_eq!(read.join().unwrap(), b"hello");
        });
        client.join().unwrap();
    }

    #[test]
    fn one_program_owns_the_name() {
        let (listener, name) = listener("own");
        assert!(PipeListener::exists(&name));
        assert!(PipeListener::bind(&name).is_err());
        // 几个一起连，都等得到。
        let clients: Vec<_> = (0..3).map(|_| (connect(&name), listener.accept().unwrap())).collect();
        drop((clients, listener));
        assert!(!PipeListener::exists(&name));
    }
}

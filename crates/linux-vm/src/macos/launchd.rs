//! launchd 替这个进程占着的 socket。

use std::{
    ffi::CString,
    io,
    os::fd::{FromRawFd, OwnedFd},
    ptr,
};

unsafe extern "C" {
    fn launch_activate_socket(name: *const libc::c_char, fds: *mut *mut libc::c_int, count: *mut usize) -> libc::c_int;
}

/// 接过 LaunchAgent 的 `Sockets` 里叫 `name` 的几个在听的 socket，每个名字只能接一次。不是 launchd 拉起的进程报错。
pub fn activated(name: &str) -> io::Result<Vec<OwnedFd>> {
    let name = CString::new(name)?;
    let (mut fds, mut count) = (ptr::null_mut(), 0);
    // SAFETY: `name` 活到调用之后，另外两个指向本地变量。成了时 `fds` 是 `count` 个归调用方的描述符，数组用 malloc 分的。
    unsafe {
        match launch_activate_socket(name.as_ptr(), &mut fds, &mut count) {
            0 => {}
            code => return Err(io::Error::from_raw_os_error(code)),
        }
        let taken = (0..count).map(|index| OwnedFd::from_raw_fd(*fds.add(index))).collect();
        libc::free(fds.cast());
        Ok(taken)
    }
}

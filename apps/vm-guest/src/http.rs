//! 经 Unix socket 问 dockerd 和 Kubernetes。

use std::{
    io::{self, BufRead, BufReader, Read, Write},
    os::unix::net::UnixStream,
};

/// 问 `socket` 那头一件事，返回读到正文开头的连接。用 HTTP/1.0：正文不分块，读到头就是完了。
pub fn get(socket: &str, path: &str) -> io::Result<BufReader<UnixStream>> {
    let mut stream = UnixStream::connect(socket)?;
    write!(stream, "GET {path} HTTP/1.0\r\nHost: localhost\r\n\r\n")?;
    let mut reply = BufReader::new(stream);
    let mut line = String::new();
    reply.read_line(&mut line)?;
    let status: u16 = line.split(' ').nth(1).and_then(|code| code.parse().ok()).unwrap_or_default();
    loop {
        let mut header = String::new();
        if reply.read_line(&mut header)? == 0 || header.trim_end().is_empty() {
            break;
        }
    }
    if (200..300).contains(&status) {
        return Ok(reply);
    }
    let mut reason = String::new();
    let _ = reply.take(4096).read_to_string(&mut reason);
    Err(io::Error::other(format!("{socket} answered {status}: {reason}")))
}

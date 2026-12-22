//! 门禁阶段给 rustls 用的 TCP 连接：整段的读写都不超过同一个截止时刻。

use std::{
    io::{self, Read, Write},
    net::TcpStream,
    time::{Duration, Instant},
};

/// 读写都不超过 `until` 的 TCP 连接。
pub(crate) struct Deadline {
    pub(crate) tcp: TcpStream,
    pub(crate) until: Instant,
}

impl Deadline {
    fn left(&self) -> io::Result<Duration> {
        self.until.checked_duration_since(Instant::now()).filter(|left| !left.is_zero()).ok_or_else(expired)
    }
}

fn expired() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "timed out during the gate")
}

/// 超时（`SO_RCVTIMEO` 到了时系统报的是 `WouldBlock`）一律报成 `TimedOut`，rustls 不会当成「等一下再试」。
fn timed_out(err: io::Error) -> io::Error {
    if err.kind() == io::ErrorKind::WouldBlock { expired() } else { err }
}

impl Read for Deadline {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.tcp.set_read_timeout(Some(self.left()?))?;
        self.tcp.read(buf).map_err(timed_out)
    }
}

impl Write for Deadline {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.tcp.set_write_timeout(Some(self.left()?))?;
        self.tcp.write(buf).map_err(timed_out)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.tcp.flush()
    }
}

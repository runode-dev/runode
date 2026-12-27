//! 一条 TLS 连接的服务端，两个线程一读一写。

use std::{
    io::{self, Read, Write},
    net::{Shutdown, TcpStream},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use rustls::{ServerConfig, ServerConnection, server::Accepted};

use crate::splice::Duplex;

/// 握好了手的一条连接。读的那边等 TCP 时不占着 `connection`，也从不往 TCP 上写：对面先顾着发、还不收的时候，
/// 写会一直等着，那样两边就都卡住了。
pub struct Tls {
    stream: TcpStream,
    connection: Mutex<ServerConnection>,
    /// 从 TCP 上读来、还没交给 `connection` 的密文。
    incoming: Mutex<io::Cursor<Vec<u8>>>,
    /// 从 `connection` 取出来、正往 TCP 上写的密文；取和写之间一直占着，先取的才先写。
    outgoing: Mutex<Vec<u8>>,
}

impl Tls {
    /// 接着 `accepted` 握完手，`rest` 是 ClientHello 后面已经读到的字节。
    pub fn accept(stream: TcpStream, accepted: Accepted, rest: Vec<u8>, config: Arc<ServerConfig>) -> io::Result<Self> {
        let mut connection = accepted.into_connection(config).map_err(|(err, mut alert)| {
            let _ = alert.write_all(&mut &stream);
            io::Error::other(err)
        })?;
        // 交给它的马上全部取走。
        connection.set_buffer_limit(None);
        let mut incoming = io::Cursor::new(rest);
        connection.complete_io(&mut Handshake { rest: &mut incoming, stream: &stream })?;
        Ok(Self {
            stream,
            connection: Mutex::new(connection),
            incoming: Mutex::new(incoming),
            outgoing: Mutex::default(),
        })
    }

    /// 让 `say` 往连接里写，再把密文都发出去。
    fn send(&self, say: impl FnOnce(&mut ServerConnection) -> io::Result<()>) -> io::Result<()> {
        let mut outgoing = lock(&self.outgoing);
        outgoing.clear();
        {
            let mut connection = lock(&self.connection);
            say(&mut connection)?;
            while connection.wants_write() {
                connection.write_tls(&mut *outgoing)?;
            }
        }
        (&self.stream).write_all(&outgoing)
    }
}

impl Duplex for Tls {
    fn read(&self, buffer: &mut [u8]) -> io::Result<usize> {
        let mut incoming = lock(&self.incoming);
        loop {
            {
                let mut connection = lock(&self.connection);
                match connection.reader().read(buffer) {
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => {}
                    read => return read,
                }
                // 解出来的取空了才接着解，`connection` 攒不了多少。
                if incoming.position() < incoming.get_ref().len() as u64 {
                    connection.read_tls(&mut *incoming)?;
                    connection.process_new_packets().map_err(io::Error::other)?;
                    continue;
                }
            }
            let mut bytes = std::mem::take(&mut *incoming).into_inner();
            bytes.resize(CHUNK, 0);
            let len = (&self.stream).read(&mut bytes)?;
            bytes.truncate(len);
            *incoming = io::Cursor::new(bytes);
            if len == 0 {
                // 记下 TCP 断了：没有先说 close_notify 的，下一轮报错。
                lock(&self.connection).read_tls(&mut io::empty())?;
            }
        }
    }

    fn write_all(&self, data: &[u8]) -> io::Result<()> {
        self.send(|connection| connection.writer().write_all(data))
    }

    fn finish_writing(&self) {
        let _ = self.send(|connection| {
            connection.send_close_notify();
            Ok(())
        });
        let _ = self.stream.shutdown(Shutdown::Write);
    }
}

/// 一次最多从 TCP 上读多少，够装下一条最长的 TLS 记录。
const CHUNK: usize = 32 << 10;

/// 握手时的 TCP：先读已经读到的，再读新来的。
struct Handshake<'a> {
    rest: &'a mut io::Cursor<Vec<u8>>,
    stream: &'a TcpStream,
}

impl Read for Handshake<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        match self.rest.read(buffer)? {
            0 => self.stream.read(buffer),
            len => Ok(len),
        }
    }
}

impl Write for Handshake<'_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.stream.write(data)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

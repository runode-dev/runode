//! 把两条连接接在一起，虚拟机里外都用。

use std::{
    io::{self, Read, Write},
    net::{Shutdown, TcpStream},
    os::unix::net::UnixStream,
    sync::Arc,
    thread,
};

/// 两头都能读写、能只关写的那一半。
pub trait Duplex: Send + Sync + 'static {
    fn read(&self, buffer: &mut [u8]) -> io::Result<usize>;
    fn write_all(&self, data: &[u8]) -> io::Result<()>;
    fn finish_writing(&self);
}

macro_rules! duplex {
    ($($ty:ty),*) => {$(
        impl Duplex for $ty {
            fn read(&self, buffer: &mut [u8]) -> io::Result<usize> {
                (&mut &*self).read(buffer)
            }

            fn write_all(&self, data: &[u8]) -> io::Result<()> {
                (&mut &*self).write_all(data)
            }

            fn finish_writing(&self) {
                let _ = self.shutdown(Shutdown::Write);
            }
        }
    )*};
}

duplex!(TcpStream, UnixStream);

/// 一次最多抄多少。
const CHUNK: usize = 256 << 10;

/// 两边互相抄，一边写完了就把另一边的写端关上，两边都完了才返回。
pub fn splice(a: impl Duplex, b: impl Duplex) {
    let (a, b) = (Arc::new(a), Arc::new(b));
    let there = {
        let (a, b) = (Arc::clone(&a), Arc::clone(&b));
        thread::spawn(move || pump(&*a, &*b))
    };
    pump(&*b, &*a);
    let _ = there.join();
}

fn pump(from: &impl Duplex, to: &impl Duplex) {
    let mut buffer = vec![0; CHUNK];
    loop {
        match from.read(&mut buffer) {
            Ok(0) => break,
            Ok(len) if to.write_all(&buffer[..len]).is_ok() => {}
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            _ => break,
        }
    }
    to.finish_writing();
}

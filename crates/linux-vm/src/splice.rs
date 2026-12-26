//! 把两条连接接在一起，小 Linux 里外都用。

use std::{
    io::{self, Read, Write},
    net::{Shutdown, TcpStream},
    sync::{Arc, Mutex, PoisonError},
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

duplex!(TcpStream);
#[cfg(unix)]
duplex!(std::os::unix::net::UnixStream);

/// 在 `T` 上把两边的话各分成一段一段：前面四个字节是这一段多长（高位在前），长度是零的表示这一边说完了，另一边还能接着说。
/// WSL 转 localhost 的连接时，见到一边关了就把两边都断开，所以不能靠只关写的那一半说「说完了」。
pub struct Framed<T> {
    stream: T,
    /// 正在读的这一段还剩多少字节；对面说完了时为空。
    left: Mutex<Option<usize>>,
}

impl<T: Duplex> Framed<T> {
    pub fn new(stream: T) -> Self {
        Self { stream, left: Mutex::new(Some(0)) }
    }

    /// 读下一段有多长。
    fn next_len(&self) -> io::Result<usize> {
        let mut head = [0; 4];
        let mut have = 0;
        while have < head.len() {
            match self.stream.read(&mut head[have..]) {
                // 没说完就断了。
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(len) => have += len,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                Err(err) => return Err(err),
            }
        }
        Ok(u32::from_be_bytes(head) as usize)
    }
}

impl<T: Duplex> Duplex for Framed<T> {
    fn read(&self, buffer: &mut [u8]) -> io::Result<usize> {
        let mut left = self.left.lock().unwrap_or_else(PoisonError::into_inner);
        if *left == Some(0) {
            *left = Some(self.next_len()?).filter(|len| *len > 0);
        }
        let Some(rest) = &mut *left else { return Ok(0) };
        let most = buffer.len().min(*rest);
        let len = self.stream.read(&mut buffer[..most])?;
        if len == 0 && most > 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        *rest -= len;
        Ok(len)
    }

    fn write_all(&self, data: &[u8]) -> io::Result<()> {
        for part in data.chunks(CHUNK) {
            let mut frame = Vec::with_capacity(4 + part.len());
            frame.extend((part.len() as u32).to_be_bytes());
            frame.extend(part);
            self.stream.write_all(&frame)?;
        }
        Ok(())
    }

    fn finish_writing(&self) {
        let _ = self.stream.write_all(&[0; 4]);
    }
}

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

/// 把 `from` 说的抄给 `to`，说完了关上 `to` 的写端。
pub(crate) fn pump(from: &impl Duplex, to: &impl Duplex) {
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

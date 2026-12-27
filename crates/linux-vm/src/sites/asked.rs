//! 从一条连接开头的几个字节认出它连的是哪个域名。

use std::{io, net::TcpStream, time::Duration};

use rustls::server::{Accepted, Acceptor};

use super::{is_local, normal};
use crate::splice::Duplex;

/// 对面这么久没说话就不等它先开口了。
const QUIET: Duration = Duration::from_millis(300);

/// 读到这么多还认不出来的，不再等。
const LIMIT: usize = 64 << 10;

/// 一条连接连的是什么。域名都在 `DOMAIN` 下，照 `normal` 的写法。
pub enum Asked {
    Http(String),
    /// 后面是握了一半的手，和 ClientHello 后面的字节。
    Https(String, Box<Accepted>, Vec<u8>),
    Other,
}

/// 等 `stream` 上来字节或者对面关了，对面一直不说话时为假。
pub fn speaks(stream: &TcpStream) -> io::Result<bool> {
    stream.set_read_timeout(Some(QUIET))?;
    // 不取走：在 Windows 上，等到时候没等着的那次读可能丢掉正好来的字节。
    let peeked = stream.peek(&mut [0]);
    stream.set_read_timeout(None)?;
    match peeked {
        Ok(_) => Ok(true),
        Err(err) if matches!(err.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => Ok(false),
        Err(err) => Err(err),
    }
}

/// 读到认出来为止，连同读到的字节一起返回。`impatient` 时，说了一点又停下的当作别的协议：它可能在等回话。
pub fn hear(stream: &TcpStream, https: bool, impatient: bool) -> io::Result<(Asked, Vec<u8>)> {
    let recognize = if https { tls } else { http };
    let (mut heard, mut chunk) = (Vec::new(), [0; 4096]);
    while heard.len() < LIMIT {
        if impatient && !heard.is_empty() && !speaks(stream)? {
            break;
        }
        match Duplex::read(stream, &mut chunk) {
            Ok(0) => break,
            Ok(len) => heard.extend(&chunk[..len]),
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
        if let Some(asked) = recognize(&heard) {
            return Ok((asked, heard));
        }
    }
    Ok((Asked::Other, heard))
}

/// 看 HTTP 请求头里的 `Host`，还看不出来时为空。
fn http(heard: &[u8]) -> Option<Asked> {
    let mut lines = heard.split_inclusive(|byte| *byte == b'\n');
    let first = lines.next()?;
    let method = first.split(|byte| *byte == b' ').next()?;
    if !method.iter().all(|byte| byte.is_ascii_uppercase() || *byte == b'-') {
        return Some(Asked::Other);
    }
    if first.ends_with(b"\n") && !first.trim_ascii_end().rsplit(|byte| *byte == b' ').next()?.starts_with(b"HTTP/1.") {
        return Some(Asked::Other);
    }
    for line in lines.filter(|line| line.ends_with(b"\n")) {
        let line = String::from_utf8_lossy(line);
        let line = line.trim_ascii_end();
        if line.is_empty() {
            return Some(Asked::Other);
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("host")
        {
            let value = value.trim_ascii();
            let port = |port: &str| port.bytes().all(|byte| byte.is_ascii_digit());
            let host = value.rsplit_once(':').filter(|(_, tail)| port(tail)).map_or(value, |(host, _)| host);
            let host = normal(host);
            return Some(if is_local(&host) { Asked::Http(host) } else { Asked::Other });
        }
    }
    None
}

/// 看 TLS 的 ClientHello 里的 SNI，还没收全时为空。
fn tls(heard: &[u8]) -> Option<Asked> {
    let (mut acceptor, mut rest) = (Acceptor::default(), heard);
    while !rest.is_empty() {
        let accepted = acceptor.read_tls(&mut rest).ok().and_then(|_| acceptor.accept().ok());
        let Some(accepted) = accepted else { return Some(Asked::Other) };
        if let Some(accepted) = accepted {
            let domain = accepted.client_hello().server_name().map(normal).filter(|domain| is_local(domain));
            return Some(match domain {
                Some(domain) => Asked::Https(domain, Box::new(accepted), rest.to_vec()),
                None => Asked::Other,
            });
        }
    }
    None
}

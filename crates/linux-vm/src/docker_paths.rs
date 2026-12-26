//! Windows 上的 docker 把要挂载的目录原样写成 `C:\src`，小 Linux 里的 dockerd 认不得：转给它之前换成那里的路径。

use std::{
    io::{self, BufRead, BufReader, Read},
    sync::Arc,
    thread,
};

use serde_json::Value;

use crate::splice::{Duplex, pump};

/// 请求的头和建容器的请求的内容最长多少字节，更长的不看，原样转。
const LIMIT: u64 = 16 << 20;

/// `path` 在小 Linux 里是哪里：WSL 把每个盘挂在 `/mnt` 下。不在盘符下面的（网络共享、别的发行版里的）为空。
pub fn inside(path: &str) -> Option<String> {
    let path = path.strip_prefix(r"\\?\").unwrap_or(path);
    let drive = path.chars().next().filter(char::is_ascii_alphabetic)?;
    let rest = path[1..].strip_prefix(':').filter(|rest| rest.starts_with(['\\', '/']))?;
    let rest = rest.replace('\\', "/");
    Some(format!("/mnt/{}{}", drive.to_ascii_lowercase(), rest.trim_end_matches('/')))
}

/// `docker run -v` 的写法：`C:\src:/app:ro`。
fn bind_inside(bind: &str) -> Option<String> {
    // 盘符后面的冒号不算。
    let end = 2 + bind.get(2..)?.find(':')?;
    Some(format!("{}{}", inside(&bind[..end])?, &bind[end..]))
}

/// 换掉建容器的请求里的路径；没有要换的时为空。
fn rewrite(body: &[u8]) -> Option<Vec<u8>> {
    let mut request: Value = serde_json::from_slice(body).ok()?;
    let host = request.get_mut("HostConfig")?;
    let mut changed = false;
    let mut replace = |value: &mut Value, inside: fn(&str) -> Option<String>| {
        if let Some(path) = value.as_str().and_then(inside) {
            *value = path.into();
            changed = true;
        }
    };
    for bind in host.get_mut("Binds").and_then(Value::as_array_mut).into_iter().flatten() {
        replace(bind, bind_inside);
    }
    for mount in host.get_mut("Mounts").and_then(Value::as_array_mut).into_iter().flatten() {
        if mount["Type"] == "bind"
            && let Some(source) = mount.get_mut("Source")
        {
            replace(source, inside);
        }
    }
    changed.then(|| request.to_string().into_bytes())
}

/// 把 `client` 的请求转给 `docker`，路上换掉挂载的路径；`docker` 说的原样转回去。两边都完了才返回。
pub fn relay_docker(client: impl Duplex, docker: impl Duplex) {
    let (client, docker) = (Arc::new(client), Arc::new(docker));
    let back = {
        let (client, docker) = (Arc::clone(&client), Arc::clone(&docker));
        thread::spawn(move || pump(&*docker, &*client))
    };
    let _ = forward(&mut BufReader::with_capacity(64 << 10, Reader(&*client)), &*docker);
    docker.finish_writing();
    let _ = back.join();
}

struct Reader<'a, T>(&'a T);

impl<T: Duplex> Read for Reader<'_, T> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.0.read(buffer)
    }
}

/// 一个请求的内容有多长。
#[derive(Debug, PartialEq, Eq)]
enum Body {
    Length(u64),
    Chunked,
    /// 从这里起不再是一个个请求：换了别的协议，或者看不懂。
    Raw,
}

/// 逐个请求地转，直到 `client` 说完。
fn forward(client: &mut impl BufRead, docker: &impl Duplex) -> io::Result<()> {
    loop {
        let head = read_head(client)?;
        if head.is_empty() {
            return Ok(());
        }
        let (is_create, body) = understand(&head);
        match body {
            Body::Raw => {
                docker.write_all(&head)?;
                return copy(client, docker, u64::MAX);
            }
            Body::Length(len) if is_create && len <= LIMIT => {
                let mut content = vec![0; len as usize];
                client.read_exact(&mut content)?;
                create(&head, &content, docker)?;
            }
            Body::Chunked if is_create => {
                let content = read_chunks(client)?;
                create(&head, &content, docker)?;
            }
            Body::Length(len) => {
                docker.write_all(&head)?;
                copy(client, docker, len)?;
            }
            Body::Chunked => {
                docker.write_all(&head)?;
                copy_chunks(client, docker)?;
            }
        }
    }
}

/// 读到空行为止，连同空行；对面说完了时为空。
fn read_head(client: &mut impl BufRead) -> io::Result<Vec<u8>> {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        // 太长的不再等空行，当成看不懂的原样转。
        if client.by_ref().take(LIMIT).read_until(b'\n', &mut head)? == 0 || head.len() as u64 > LIMIT {
            break;
        }
    }
    Ok(head)
}

/// 是不是建容器，内容有多长。
fn understand(head: &[u8]) -> (bool, Body) {
    let mut lines = std::str::from_utf8(head).unwrap_or_default().split("\r\n");
    let mut request = lines.next().unwrap_or_default().split(' ');
    let (method, target) = (request.next(), request.next().unwrap_or_default());
    if request.next() != Some("HTTP/1.1") || !head.ends_with(b"\r\n\r\n") {
        return (false, Body::Raw);
    }
    let path = target.split('?').next().unwrap_or_default();
    let is_create = method == Some("POST") && path.ends_with("/containers/create");
    let mut body = Body::Length(0);
    for (name, value) in lines.filter_map(|line| line.split_once(':')) {
        let value = value.trim();
        match name.to_ascii_lowercase().as_str() {
            "upgrade" => return (is_create, Body::Raw),
            "transfer-encoding" if value.eq_ignore_ascii_case("chunked") => body = Body::Chunked,
            "content-length" if body != Body::Chunked => body = value.parse().map_or(Body::Raw, Body::Length),
            _ => {}
        }
    }
    (is_create, body)
}

/// 转一个建容器的请求，内容已经读全了。
fn create(head: &[u8], content: &[u8], docker: &impl Duplex) -> io::Result<()> {
    let changed = rewrite(content);
    let content = changed.as_deref().unwrap_or(content);
    let mut request = Vec::new();
    for line in head.split_inclusive(|byte| *byte == b'\n').filter(|line| *line != b"\r\n") {
        let name = line.split(|byte| *byte == b':').next().unwrap_or_default().to_ascii_lowercase();
        if name != b"content-length" && name != b"transfer-encoding" {
            request.extend(line);
        }
    }
    request.extend(format!("Content-Length: {}\r\n\r\n", content.len()).bytes());
    request.extend(content);
    docker.write_all(&request)
}

/// 读一块的头一行，返回它和这一块有多长。
fn read_chunk_line(client: &mut impl BufRead) -> io::Result<(Vec<u8>, u64)> {
    let mut line = Vec::new();
    client.by_ref().take(LIMIT).read_until(b'\n', &mut line)?;
    let size = line.split(|byte| *byte == b';').next().and_then(|size| std::str::from_utf8(size).ok());
    let size = size.and_then(|size| u64::from_str_radix(size.trim(), 16).ok());
    Ok((line, size.ok_or(io::ErrorKind::InvalidData)?))
}

/// 读到最后一块为止，返回拼好的内容。
fn read_chunks(client: &mut impl BufRead) -> io::Result<Vec<u8>> {
    let mut content = Vec::new();
    loop {
        let (_, size) = read_chunk_line(client)?;
        if size == 0 {
            // 最后一块后面还可以有几行头，也以空行结束。
            let mut line = Vec::new();
            while client.read_until(b'\n', &mut line)? > 0 && line != b"\r\n" {
                line.clear();
            }
            return Ok(content);
        }
        if content.len() as u64 + size > LIMIT {
            return Err(io::ErrorKind::InvalidData.into());
        }
        client.by_ref().take(size).read_to_end(&mut content)?;
        client.read_exact(&mut [0; 2])?;
    }
}

/// 原样转到最后一块为止。
fn copy_chunks(client: &mut impl BufRead, docker: &impl Duplex) -> io::Result<()> {
    loop {
        let (mut line, size) = read_chunk_line(client)?;
        docker.write_all(&line)?;
        if size > 0 {
            copy(client, docker, size + 2)?;
            continue;
        }
        while line != b"\r\n" {
            line.clear();
            if client.read_until(b'\n', &mut line)? == 0 {
                break;
            }
            docker.write_all(&line)?;
        }
        return Ok(());
    }
}

/// 转 `len` 个字节，对面先说完了就到那里为止。
fn copy(client: &mut impl BufRead, docker: &impl Duplex, mut len: u64) -> io::Result<()> {
    while len > 0 {
        let ready = client.fill_buf()?;
        if ready.is_empty() {
            break;
        }
        let part = ready.len().min(usize::try_from(len).unwrap_or(usize::MAX));
        docker.write_all(&ready[..part])?;
        client.consume(part);
        len -= part as u64;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::net::{Shutdown, TcpListener, TcpStream};

    use super::*;

    #[test]
    fn a_drive_is_under_mnt() {
        assert_eq!(inside(r"C:\Users\me\src").unwrap(), "/mnt/c/Users/me/src");
        assert_eq!(inside("d:/data/").unwrap(), "/mnt/d/data");
        assert_eq!(inside(r"\\?\C:\").unwrap(), "/mnt/c");
        for path in [r"\\server\share", "/var/run/docker.sock", "data", "C:", "C:src", ""] {
            assert_eq!(inside(path), None, "{path}");
        }
        assert_eq!(bind_inside(r"C:\src:/app:ro").unwrap(), "/mnt/c/src:/app:ro");
        assert_eq!(bind_inside("data:/app"), None);
        assert_eq!(bind_inside("目录:/app"), None);
    }

    /// 一头写 `said`、写完关上，返回另一头的 dockerd 收到的。
    fn relayed(said: &[u8]) -> Vec<u8> {
        let pair = || {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let near = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
            (near, listener.accept().unwrap().0)
        };
        let ((mut user, client), (docker, mut dockerd)) = (pair(), pair());
        let relay = thread::spawn(move || relay_docker(client, docker));
        user.write_all(said).unwrap();
        user.shutdown(Shutdown::Write).unwrap();
        let mut heard = Vec::new();
        dockerd.read_to_end(&mut heard).unwrap();
        dockerd.write_all(b"done").unwrap();
        drop(dockerd);
        let mut answer = String::new();
        user.read_to_string(&mut answer).unwrap();
        assert_eq!(answer, "done");
        relay.join().unwrap();
        heard
    }

    const CREATE: &str = "POST /v1.51/containers/create?name=web HTTP/1.1\r\nHost: docker\r\n";

    /// 收到的最后一个请求的内容，长度要和头里写的一样。
    fn content(heard: &[u8]) -> Value {
        let heard = std::str::from_utf8(heard).unwrap();
        let (head, body) = heard.rsplit_once("\r\n\r\n").unwrap();
        assert!(head.ends_with(&format!("Content-Length: {}", body.len())), "{head}");
        assert!(!head.contains("chunked"), "{head}");
        serde_json::from_str(body).unwrap()
    }

    #[test]
    fn only_the_directories_of_a_new_container_change() {
        let body = serde_json::json!({
            "Image": r"C:\image",
            "Cmd": [r"C:\src:/app"],
            "HostConfig": {
                "Binds": [r"C:\src:/app:ro", "cache:/cache"],
                "Mounts": [
                    {"Type": "bind", "Source": r"D:\data", "Target": "/data"},
                    {"Type": "volume", "Source": r"D:\data", "Target": "/volume"},
                ],
                "Memory": 9_007_199_254_740_993_u64,
            },
        });
        let text = body.to_string();
        // 同一条连接上前面还有别的请求。
        let before = "GET /_ping HTTP/1.1\r\nHost: docker\r\n\r\n";
        let heard = relayed(format!("{before}{CREATE}Content-Length: {}\r\n\r\n{text}", text.len()).as_bytes());
        assert!(heard.starts_with(format!("{before}{CREATE}").as_bytes()));
        let mut wanted = body;
        wanted["HostConfig"]["Binds"][0] = "/mnt/c/src:/app:ro".into();
        wanted["HostConfig"]["Mounts"][0]["Source"] = "/mnt/d/data".into();
        assert_eq!(content(&heard), wanted);

        // 分块发的也一样，块可以从字符中间断开。
        let (first, second) = text.split_at(100);
        let chunks = format!("{:x}\r\n{first}\r\n{:x};x=1\r\n{second}\r\n0\r\n\r\n", first.len(), second.len());
        let heard = relayed(format!("{CREATE}Transfer-Encoding: chunked\r\n\r\n{chunks}").as_bytes());
        assert_eq!(content(&heard), wanted);
    }

    #[test]
    fn everything_else_passes_unchanged() {
        let bind = r#"{"HostConfig":{"Binds":["C:\\src:/app"]}}"#;
        let create = format!("{CREATE}Content-Length: {}\r\n\r\n{bind}", bind.len());
        let nothing = format!("{CREATE}Content-Length: 2\r\n\r\n{{}}");
        let chunked = "POST /build HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n0\r\nSum: 1\r\n\r\n";
        for said in [
            // 换了协议以后的字节，再像请求也不动。
            format!("POST /exec/1/start HTTP/1.1\r\nUpgrade: tcp\r\nContent-Length: 2\r\n\r\n{{}}{create}"),
            format!("{chunked}{nothing}"),
            format!("POST /images/load HTTP/1.1\r\nContent-Length: {}\r\n\r\n{create}", create.len()),
            "\x16\x03\x01 not http".into(),
            String::new(),
        ] {
            assert_eq!(String::from_utf8(relayed(said.as_bytes())).unwrap(), said);
        }
    }
}

use std::{
    io::{Read, Write},
    net::{Shutdown, TcpListener},
    time::Duration,
};

use rustls::{
    ClientConfig, ClientConnection, RootCertStore, StreamOwned,
    pki_types::{CertificateDer, ServerName},
};

use super::*;

/// 一个测试自己的目录，用完删掉。
pub struct Scratch(pub PathBuf);

impl Scratch {
    pub fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("runode-sites-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// 收到什么就回什么的容器，开口先说自己是哪个 `Open`。
const ECHO: Ipv4Addr = Ipv4Addr::new(10, 0, 0, 1);
/// 连不进虚拟机。
const UNREACHABLE: Ipv4Addr = Ipv4Addr::new(10, 0, 0, 2);
/// 里面连不上它，只好断开。
const SILENT: Ipv4Addr = Ipv4Addr::new(10, 0, 0, 3);
/// 边收边发，两边互不相等：发 `LOTS` 字节，收到的字节数最后写上。
const BUSY: Ipv4Addr = Ipv4Addr::new(10, 0, 0, 4);

const LOTS: usize = 8 << 20;

const PORTS: [u16; 2] = [1080, 1443];

/// 服务器先开口的端口；别的端口和 `ECHO` 一样。
const TALKS_FIRST: u16 = 1025;

/// 连进虚拟机的一对流：外面的和里面的。
pub fn inside_pair() -> io::Result<(Stream, Stream)> {
    #[cfg(unix)]
    return Stream::pair();
    #[cfg(windows)]
    {
        let (near, far) = tcp_pair();
        Ok((Stream::new(near), Stream::new(far)))
    }
}

fn tcp_pair() -> (TcpStream, TcpStream) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let near = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    (near, listener.accept().unwrap().0)
}

fn act(open: Open, stream: Stream) {
    match open {
        Open::Container(SILENT) => {}
        Open::Container(BUSY) => {
            let stream = Arc::new(stream);
            let sending = {
                let stream = Arc::clone(&stream);
                thread::spawn(move || stream.write_all(&vec![b'x'; LOTS]).unwrap())
            };
            let (mut heard, mut buffer) = (0, vec![0; 64 << 10]);
            while let Ok(len @ 1..) = Duplex::read(&*stream, &mut buffer) {
                heard += len;
            }
            sending.join().unwrap();
            Duplex::write_all(&*stream, heard.to_string().as_bytes()).unwrap();
            stream.finish_writing();
        }
        open => {
            let mut buffer = [0; 1024];
            let first = if open == Open::Tcp(TALKS_FIRST) { 0 } else { Duplex::read(&stream, &mut buffer).unwrap() };
            Duplex::write_all(&stream, format!("{open:?} ").as_bytes()).unwrap();
            Duplex::write_all(&stream, &buffer[..first]).unwrap();
            pump(&stream, &stream);
        }
    }
}

/// 有 `echo`、`unreachable`、`silent`、`busy` 四个域名，网页用 `PORTS`。
fn sites(scratch: &Scratch) -> Arc<Sites> {
    let connect: Connect = Arc::new(|open| {
        if open == Open::Container(UNREACHABLE) {
            return Err(io::ErrorKind::ConnectionRefused.into());
        }
        let (outside, inside) = inside_pair()?;
        thread::spawn(move || act(open, inside));
        Ok(outside)
    });
    let sites = Sites::on(&scratch.0, connect, PORTS);
    *lock(&sites.containers) = [("echo", ECHO), ("unreachable", UNREACHABLE), ("silent", SILENT), ("busy", BUSY)]
        .map(|(name, address)| (format!("{name}.{DOMAIN}"), address))
        .into();
    sites
}

/// 连上 `port`，等太久就算失败。
fn client(sites: &Arc<Sites>, port: u16, published: bool) -> TcpStream {
    let (client, server) = tcp_pair();
    client.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    client.set_write_timeout(Some(Duration::from_secs(10))).unwrap();
    let sites = Arc::clone(sites);
    thread::spawn(move || sites.serve(server, port, published));
    client
}

/// 说完 `parts`（两段之间停一下）、收完回话。
fn ask(mut client: TcpStream, parts: &[&str]) -> String {
    for (index, part) in parts.iter().enumerate() {
        if index > 0 {
            thread::sleep(Duration::from_millis(30));
        }
        client.write_all(part.as_bytes()).unwrap();
    }
    client.shutdown(Shutdown::Write).unwrap();
    let mut answer = String::new();
    client.read_to_string(&mut answer).unwrap();
    answer
}

fn get(host: &str) -> String {
    format!("GET / HTTP/1.1\r\nAccept: */*\r\nHost: {host}\r\n\r\n")
}

#[test]
fn domains_are_whole_and_sorted() {
    let scratch = Scratch::new("set");
    let sites = Sites::on(&scratch.0, Arc::new(|_| Err(io::ErrorKind::Unsupported.into())), PORTS);
    assert!(sites.ports().is_empty());
    let site = |name: &str| wire::Site { name: name.into(), container: format!("id of {name}"), address: ECHO };
    // 只在这个测试里用的名字，公布一下马上撤回。
    let names = ["runode-test", "runode-test-1"];
    let whole = |name: &str| Site { domain: format!("{name}.{DOMAIN}"), container: format!("id of {name}") };
    assert_eq!(sites.set(&names.map(site)), [whole(names[1]), whole(names[0])]);
    assert_eq!(sites.ports(), PORTS);
    assert_eq!(sites.set(&[]), []);
    assert!(sites.ports().is_empty());
}

#[test]
fn a_request_goes_to_the_container_it_names() {
    let scratch = Scratch::new("http");
    let sites = sites(&scratch);
    let label = format!("{:?} ", Open::Container(ECHO));
    for published in [false, true] {
        for host in [format!("echo.{DOMAIN}"), format!("Echo.{DOMAIN}.:1080").to_uppercase()] {
            // 后面跟着的不是 HTTP 也照样转。
            let request = get(&host) + "\0then anything";
            let (start, rest) = request.split_at(request.len() - 40);
            let (one, two) = start.split_at(7);
            // 有容器开了这个端口时，停得久了就不再当成 HTTP 等下去。
            let parts = if published { &[&*request][..] } else { &[one, two, rest] };
            assert_eq!(ask(client(&sites, 1080, published), parts), format!("{label}{request}"));
        }
    }
}

#[test]
fn a_domain_without_an_answer_says_why() {
    let scratch = Scratch::new("refuse");
    let sites = sites(&scratch);
    for published in [false, true] {
        let answer = |name: &str| ask(client(&sites, 1080, published), &[&get(&format!("{name}.{DOMAIN}"))]);
        let missing = answer("missing");
        assert!(missing.starts_with("HTTP/1.1 404 "), "{missing}");
        assert!(missing.ends_with(&format!("\r\n\r\nNo running container is called missing.{DOMAIN}.\n")), "{missing}");
        for name in ["unreachable", "silent"] {
            let answer = answer(name);
            assert!(answer.starts_with("HTTP/1.1 502 "), "{name}: {answer}");
        }
    }
}

#[test]
fn everything_else_goes_to_the_published_port() {
    let scratch = Scratch::new("raw");
    let sites = sites(&scratch);
    let endless = format!("GET / HTTP/1.1\r\nX: {}", "x".repeat(LIMIT_AND_MORE));
    let requests =
        [&get("localhost"), &get("example.com:80"), "\x01\x02\x03", "HELO there\r\n", "GET /\r\n\r\n", &endless];
    for request in requests {
        for port in PORTS {
            assert_eq!(ask(client(&sites, port, true), &[request]), format!("{:?} {request}", Open::Tcp(port)));
            let answer = ask(client(&sites, port, false), &[request]);
            assert!(answer.starts_with("HTTP/1.1 404 "), "{answer}");
        }
    }
}

const LIMIT_AND_MORE: usize = 100 << 10;

/// 说到一半停下等回话的，和一直等着服务器先开口的，都不会卡住。
#[test]
fn nobody_waits_forever() {
    let scratch = Scratch::new("quiet");
    let connect = Arc::clone(&sites(&scratch).connect);
    let sites = Sites::on(&scratch.0, connect, [TALKS_FIRST, 1443]);
    let hear = |mut client: &TcpStream, expected: &str| {
        let mut heard = vec![0; expected.len()];
        client.read_exact(&mut heard).unwrap();
        assert_eq!(String::from_utf8(heard).unwrap(), expected);
    };
    let half = client(&sites, 1443, true);
    (&half).write_all(b"PING").unwrap();
    hear(&half, &format!("{:?} PING", Open::Tcp(1443)));

    let quiet = client(&sites, TALKS_FIRST, true);
    hear(&quiet, &format!("{:?} ", Open::Tcp(TALKS_FIRST)));
    // 已经接上了，后面像 HTTP 的也原样转。
    let request = get(&format!("echo.{DOMAIN}"));
    (&quiet).write_all(request.as_bytes()).unwrap();
    hear(&quiet, &request);
}

/// 浏览器会先连好几条，过一会儿才用。
#[test]
fn a_connection_opened_ahead_still_goes_where_it_asks() {
    let scratch = Scratch::new("ahead");
    let sites = sites(&scratch);
    for published in [false, true] {
        let ahead = || {
            let client = client(&sites, 1080, published);
            thread::sleep(Duration::from_millis(500));
            client
        };
        let request = get(&format!("echo.{DOMAIN}"));
        assert_eq!(ask(ahead(), &[&request]), format!("{:?} {request}", Open::Container(ECHO)));
        if published {
            let request = get("localhost");
            assert_eq!(ask(ahead(), &[&request]), format!("{:?} {request}", Open::Tcp(1080)));
        }
    }
}

type TlsClient = StreamOwned<ClientConnection, TcpStream>;

/// 信这台电脑的根证书的浏览器。
fn tls_client(scratch: &Scratch, stream: TcpStream, domain: &str) -> TlsClient {
    let mut roots = RootCertStore::empty();
    roots.add(CertificateDer::from(authority::root_certificate(&scratch.0).unwrap())).unwrap();
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    let name = ServerName::try_from(domain.to_owned()).unwrap();
    StreamOwned::new(ClientConnection::new(Arc::new(config), name).unwrap(), stream)
}

fn finish(client: &mut TlsClient) {
    client.conn.send_close_notify();
    client.conn.complete_io(&mut client.sock).unwrap();
}

#[test]
fn https_is_unwrapped_for_the_container() {
    let scratch = Scratch::new("https");
    let sites = sites(&scratch);
    let answer = |published: bool, name: &str| {
        let domain = format!("{name}.{DOMAIN}");
        let mut client = tls_client(&scratch, client(&sites, 1443, published), &domain);
        client.write_all(get(&domain).as_bytes()).unwrap();
        // 先说完，再收回话。
        finish(&mut client);
        let mut answer = String::new();
        client.read_to_string(&mut answer).unwrap();
        assert_eq!(client.conn.alpn_protocol(), Some(&b"http/1.1"[..]));
        answer
    };
    for published in [false, true] {
        let request = get(&format!("echo.{DOMAIN}"));
        assert_eq!(answer(published, "echo"), format!("{:?} {request}", Open::Container(ECHO)));
        assert!(answer(published, "missing").starts_with("HTTP/1.1 404 "));
        assert!(answer(published, "silent").starts_with("HTTP/1.1 502 "));
    }
}

/// 只写不读和只读不写都走得完：一个方向堵着时另一个方向照样走。
#[test]
fn both_directions_of_https_move_on_their_own() {
    let scratch = Scratch::new("busy");
    let sites = sites(&scratch);
    for write_first in [true, false] {
        let mut client = tls_client(&scratch, client(&sites, 1443, false), &format!("busy.{DOMAIN}"));
        let sent = vec![b'y'; LOTS];
        let mut received = vec![0; LOTS];
        if write_first {
            client.write_all(&sent).unwrap();
            client.read_exact(&mut received).unwrap();
        } else {
            client.read_exact(&mut received).unwrap();
            client.write_all(&sent).unwrap();
        }
        finish(&mut client);
        assert!(received.iter().all(|byte| *byte == b'x'));
        let mut heard = String::new();
        client.read_to_string(&mut heard).unwrap();
        assert_eq!(heard, LOTS.to_string());
    }
}

#[test]
fn tls_for_other_names_is_left_alone() {
    let scratch = Scratch::new("foreign");
    let sites = sites(&scratch);
    let hello = |published: bool| {
        let mut client = tls_client(&scratch, client(&sites, 1443, published), "example.com");
        let mut hello = Vec::new();
        client.conn.write_tls(&mut hello).unwrap();
        client.sock.write_all(&hello).unwrap();
        client.sock.shutdown(Shutdown::Write).unwrap();
        let mut answer = Vec::new();
        client.sock.read_to_end(&mut answer).unwrap();
        (hello, answer)
    };
    let (hello_sent, answer) = hello(true);
    assert!(answer == [format!("{:?} ", Open::Tcp(1443)).as_bytes(), &hello_sent].concat());
    assert!(hello(false).1.is_empty());
}

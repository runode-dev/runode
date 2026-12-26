//! 外面和小 Linux 里说的话：写出来的能读回去，读坏的报错。

use std::io::{BufReader, Cursor, Read};

use runode_linux_vm::wire::{
    DATAGRAM_LIMIT, Open, Order, Published, Report, Running, Service, Share, Start, Transport, read_datagram,
    read_line, read_open, write_datagram, write_line,
};

#[test]
fn every_order_and_report_reads_back() {
    let orders = [
        Order::Start(Start {
            clock: 1_798_272_000_000,
            shares: vec![Share { tag: "users".into(), path: "/Users".into() }],
            tools: Some("tools".into()),
            rosetta: Some("rosetta".into()),
            daemon_json: "{\n  \"debug\": true\n}".into(),
            kubernetes: true,
        }),
        Order::Kubernetes(false),
        Order::Clock(5),
        Order::Shutdown,
    ];
    let mut line = Vec::new();
    for order in &orders {
        write_line(&mut line, order).unwrap();
    }
    // 配置里的换行不能把一条拆成两行。
    assert_eq!(line.iter().filter(|&&byte| byte == b'\n').count(), orders.len());
    let mut input = BufReader::new(line.as_slice());
    for order in &orders {
        assert_eq!(read_line::<Order>(&mut input).unwrap().as_ref(), Some(order));
    }
    assert_eq!(read_line::<Order>(&mut input).unwrap(), None);

    let published = Published { port: 8080, transport: Transport::Tcp, address: Some("127.0.0.1".parse().unwrap()) };
    let reports = [
        Report::Hello { version: 1 },
        Report::Docker,
        Report::Kubernetes { config: "apiVersion: v1\n".into() },
        Report::Running(Running { containers: 2, ports: vec![published] }),
        Report::Failed { what: Service::Docker, log: "no space left on device".into() },
    ];
    for report in &reports {
        let mut line = Vec::new();
        write_line(&mut line, report).unwrap();
        assert_eq!(read_line::<Report>(&mut line.as_slice()).unwrap().as_ref(), Some(report));
    }
}

#[test]
fn a_line_cut_short_is_an_error() {
    assert!(read_line::<Order>(&mut b"\"shutdown\"".as_slice()).is_err());
}

/// 头一行后面紧跟着的字节是别人的话，要原样留给转发的那一段。
#[test]
fn the_first_line_leaves_the_rest_alone() {
    for open in [Open::Control, Open::Docker, Open::Tcp(6443), Open::Udp(53)] {
        let mut bytes = Vec::new();
        write_line(&mut bytes, &open).unwrap();
        bytes.extend(b"GET / HTTP/1.1\r\n");
        let mut input = Cursor::new(bytes);
        assert_eq!(read_open(&mut input).unwrap(), open);
        let mut rest = String::new();
        input.read_to_string(&mut rest).unwrap();
        assert_eq!(rest, "GET / HTTP/1.1\r\n");
    }
    assert!(read_open(Cursor::new(vec![b'x'; 4096])).is_err());
}

#[test]
fn datagrams_keep_their_edges() {
    let mut bytes = Vec::new();
    let packets: [&[u8]; 3] = [b"one", b"", &[7; DATAGRAM_LIMIT]];
    for packet in packets {
        write_datagram(&mut bytes, packet).unwrap();
    }
    assert!(write_datagram(&mut Vec::new(), &[0; DATAGRAM_LIMIT + 1]).is_err());
    let mut input = bytes.as_slice();
    let mut buffer = vec![0; DATAGRAM_LIMIT];
    for packet in packets {
        let len = read_datagram(&mut input, &mut buffer).unwrap().unwrap();
        assert_eq!(&buffer[..len], packet);
    }
    assert_eq!(read_datagram(&mut input, &mut buffer).unwrap(), None);
}

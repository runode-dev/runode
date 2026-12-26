//! 经过见到一边关了就把两边都断开的转发（WSL 转 localhost 就这样），`Framed` 照样能一边说完了、另一边接着说。

use std::{
    io::Read,
    net::{Shutdown, TcpListener, TcpStream},
    thread,
};

use runode_linux_vm::{Duplex, Framed, splice};

/// 一对连着的 TCP。
fn pair() -> (TcpStream, TcpStream) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let near = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    (near, listener.accept().unwrap().0)
}

/// 中间隔着那种转发的一对连接。
fn through_wsl() -> (TcpStream, TcpStream) {
    let ((near, left), (right, far)) = (pair(), pair());
    let (left_too, right_too) = (left.try_clone().unwrap(), right.try_clone().unwrap());
    let relay = |mut from: TcpStream, mut to: TcpStream| {
        thread::spawn(move || {
            let _ = std::io::copy(&mut from, &mut to);
            let _ = to.shutdown(Shutdown::Both);
            let _ = from.shutdown(Shutdown::Both);
        })
    };
    relay(left, right);
    relay(right_too, left_too);
    (near, far)
}

#[test]
fn an_answer_after_the_question_ends_gets_through() {
    let question: Vec<u8> = (0..700_000_u32).map(|index| index as u8).collect();
    let (near, far) = through_wsl();
    let (mut client, client_end) = pair();
    let (mut server, server_end) = pair();
    let ends = [
        thread::spawn(move || splice(client_end, Framed::new(near))),
        thread::spawn(move || splice(Framed::new(far), server_end)),
    ];
    let asked = question.clone();
    let asking = thread::spawn(move || {
        client.write_all(&asked).unwrap();
        client.shutdown(Shutdown::Write).unwrap();
        let mut answer = Vec::new();
        client.read_to_end(&mut answer).unwrap();
        answer
    });
    let mut heard = Vec::new();
    server.read_to_end(&mut heard).unwrap();
    assert!(heard == question);
    // 问的那边说完了才开始答。
    server.write_all(&question).unwrap();
    drop(server);
    assert!(asking.join().unwrap() == question);
    for end in ends {
        end.join().unwrap();
    }
}

#[test]
fn a_cut_connection_is_not_an_end() {
    let (near, far) = pair();
    let (near, far) = (Framed::new(near), Framed::new(far));
    near.write_all(b"half").unwrap();
    // 空的一段是「说完了」，写零个字节不能变成它。
    near.write_all(b"").unwrap();
    let mut buffer = [0; 16];
    assert_eq!(far.read(&mut buffer).unwrap(), 4);
    drop(near);
    assert!(far.read(&mut buffer).is_err());
}

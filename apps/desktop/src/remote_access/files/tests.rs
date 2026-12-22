use std::thread::{self, JoinHandle};

use runode_protocol::write_control;

use super::*;

/// 这个测试自己的空目录、在它上面跑着的服务的另一头，和跑服务的线程。家目录是这个空目录。
fn start(name: &str) -> (PathBuf, UnixStream, JoinHandle<anyhow::Result<()>>) {
    let root = std::env::temp_dir().join(format!("runode-files-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let root = runode_host::canonicalize(&root).unwrap();
    let (ours, theirs) = runode_host::socket_pair().unwrap();
    let places = Places { home: Some(root.clone()), home_trash: None };
    let server = thread::spawn(move || serve_in(&ours, &places));
    (root, theirs, server)
}

fn reply(stream: &UnixStream) -> FilesHostMsg {
    read(stream).unwrap().unwrap().message().unwrap()
}

fn ask(stream: &UnixStream, message: &FilesClientMsg) -> FilesHostMsg {
    write_control(&mut &*stream, message).unwrap();
    reply(stream)
}

fn ready(name: &str) -> (PathBuf, UnixStream, JoinHandle<anyhow::Result<()>>) {
    let (root, phone, server) = start(name);
    assert_eq!(ask(&phone, &FilesClientMsg::FilesHello { version: FILES_VERSION }), FilesHostMsg::Ready);
    (root, phone, server)
}

fn kind(reply: FilesHostMsg) -> FailureKind {
    match reply {
        FilesHostMsg::Failed { kind, .. } => kind,
        other => panic!("expected a failure: {other:?}"),
    }
}

/// 发 `Write` 和内容，内容分成两帧。
fn write(stream: &UnixStream, dir: &Path, name: &str, bytes: &[u8], mode: WriteMode) -> FilesHostMsg {
    let message = FilesClientMsg::Write { dir: text(dir), name: name.into(), len: bytes.len() as u64, mode };
    write_control(&mut &*stream, &message).unwrap();
    let (head, tail) = bytes.split_at(bytes.len() / 2);
    for part in [head, tail].into_iter().filter(|part| !part.is_empty()) {
        write_frame(&mut &*stream, FrameKind::Media, 0, part).unwrap();
    }
    reply(stream)
}

/// 发 `Read`，交回 `Content` 和随后的内容。
fn read_back(stream: &UnixStream, path: &Path, max: u64) -> (u64, FileVersion, Vec<u8>) {
    let FilesHostMsg::Content { len, size, version } = ask(stream, &FilesClientMsg::Read { path: text(path), max })
    else {
        panic!("expected content");
    };
    let mut bytes = Vec::new();
    while (bytes.len() as u64) < len {
        let frame = read(stream).unwrap().unwrap();
        assert_eq!(frame.kind, FrameKind::Media);
        bytes.extend(frame.payload);
    }
    assert_eq!(bytes.len() as u64, len);
    (size, version, bytes)
}

#[test]
fn another_version_is_told_and_dropped() {
    let (root, phone, _) = start("version");
    let reply = ask(&phone, &FilesClientMsg::FilesHello { version: FILES_VERSION + 1 });
    assert_eq!(reply, FilesHostMsg::Incompatible { version: FILES_VERSION });
    assert!(read(&phone).unwrap().is_none());
    let _ = fs::remove_dir_all(&root);
}

/// 没给路径时列家目录；目录在前，各自按名字不分大小写排，`.git` 不列，带着大小和上一级。
#[test]
fn a_listing_puts_directories_first() {
    let (root, phone, _) = ready("list");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::create_dir_all(root.join(".git")).unwrap();
    fs::write(root.join("b.txt"), "hello").unwrap();
    fs::write(root.join("A.md"), "").unwrap();
    let FilesHostMsg::Listing { path, parent, entries, truncated } = ask(&phone, &FilesClientMsg::List { path: None })
    else {
        panic!("expected a listing");
    };
    assert_eq!((path.as_str(), parent, truncated), (text(&root).as_str(), root.parent().map(text), false));
    let names: Vec<_> = entries.iter().map(|entry| (entry.name.as_str(), entry.is_dir, entry.size)).collect();
    assert_eq!(names, [("src", true, 0), ("A.md", false, 0), ("b.txt", false, 5)]);
    assert_eq!(entries[2].path, text(&root.join("b.txt")));
    assert!(entries[2].modified_ms > 0);
    let missing = ask(&phone, &FilesClientMsg::List { path: Some(text(&root.join("nope"))) });
    assert_eq!(kind(missing), FailureKind::NotFound);
    let _ = fs::remove_dir_all(&root);
}

/// 读到上限为止，`size` 报整个文件；读不了的回 `Failed`，连接照旧。
#[test]
fn a_read_stops_at_the_limit() {
    let (root, phone, _) = ready("read");
    let file = root.join("big.bin");
    let bytes: Vec<u8> = (0..(MAX_FILES_FRAME as usize * 2 + 10)).map(|i| (i % 251) as u8).collect();
    fs::write(&file, &bytes).unwrap();
    let (size, _, whole) = read_back(&phone, &file, u64::MAX);
    assert!(size == bytes.len() as u64 && whole == bytes);
    let (size, _, head) = read_back(&phone, &file, 100);
    assert!(size == bytes.len() as u64 && head == bytes[..100]);
    let missing = ask(&phone, &FilesClientMsg::Read { path: text(&root.join("nope")), max: 10 });
    assert_eq!(kind(missing), FailureKind::NotFound);
    let dir = ask(&phone, &FilesClientMsg::Read { path: text(&root), max: 10 });
    assert_eq!(kind(dir), FailureKind::Other);
    let _ = fs::remove_dir_all(&root);
}

/// 上传只新建，同名的已经有了时读完内容回 `Exists`，连接照旧；`Replace` 整个换掉。
#[test]
fn an_upload_does_not_overwrite_unless_told() {
    let (root, phone, _) = ready("upload");
    let written = write(&phone, &root, "照片.jpg", b"first", WriteMode::New);
    assert!(matches!(written, FilesHostMsg::Written { version } if version.size == 5));
    assert_eq!(fs::read(root.join("照片.jpg")).unwrap(), b"first");
    assert_eq!(kind(write(&phone, &root, "照片.jpg", b"second", WriteMode::New)), FailureKind::Exists);
    assert_eq!(fs::read(root.join("照片.jpg")).unwrap(), b"first");
    assert!(matches!(write(&phone, &root, "照片.jpg", b"second", WriteMode::Replace), FilesHostMsg::Written { .. }));
    assert_eq!(fs::read(root.join("照片.jpg")).unwrap(), b"second");
    assert!(matches!(write(&phone, &root, "empty", b"", WriteMode::New), FilesHostMsg::Written { .. }));
    assert_eq!(kind(write(&phone, &root, "../out", b"x", WriteMode::New)), FailureKind::BadName);
    assert_eq!(fs::read_dir(&root).unwrap().count(), 2, "no temporary files are left");
    let _ = fs::remove_dir_all(&root);
}

/// 存改过的文本要带着读到的版本，文件在那之后被改过就回 `Changed`，不覆盖别人的改动。
#[test]
fn an_edit_refuses_a_file_changed_since_it_was_read() {
    let (root, phone, _) = ready("edit");
    let file = root.join("notes.txt");
    fs::write(&file, "old").unwrap();
    let (_, version, _) = read_back(&phone, &file, 1000);
    let saved = write(&phone, &root, "notes.txt", b"new text", WriteMode::Edit { version });
    let FilesHostMsg::Written { version: after } = saved else { panic!("expected the edit to be saved: {saved:?}") };
    assert_eq!((fs::read(&file).unwrap(), after.size), (b"new text".to_vec(), 8));
    // 拿着旧的版本再存一次：文件已经变了。
    assert_eq!(kind(write(&phone, &root, "notes.txt", b"stale", WriteMode::Edit { version })), FailureKind::Changed);
    assert_eq!(fs::read(&file).unwrap(), b"new text");
    let _ = fs::remove_dir_all(&root);
}

/// 改的文本超过 `MAX_EDIT_BYTES` 时不收，只读不存，说好的长度对得上就连接照旧。
#[test]
fn an_edit_over_the_limit_is_refused() {
    let (root, phone, _) = ready("edit-limit");
    let version = FileVersion { size: 0, modified_ms: 0 };
    let len = MAX_EDIT_BYTES + 1;
    let message = FilesClientMsg::Write { dir: text(&root), name: "a".into(), len, mode: WriteMode::Edit { version } };
    write_control(&mut &phone, &message).unwrap();
    let chunk = vec![0; MAX_FILES_FRAME as usize];
    let mut sent = 0;
    while sent < len {
        let count = (len - sent).min(chunk.len() as u64) as usize;
        write_frame(&mut &phone, FrameKind::Media, 0, &chunk[..count]).unwrap();
        sent += count as u64;
    }
    assert_eq!(kind(reply(&phone)), FailureKind::TooLarge);
    assert_eq!(
        ask(&phone, &FilesClientMsg::Create { dir: text(&root), name: "b".into(), is_dir: false }),
        FilesHostMsg::Done
    );
    assert!(!root.join("a").exists());
    let _ = fs::remove_dir_all(&root);
}

/// 上传到一半断开时，临时文件删掉，不留半截的文件。
#[test]
fn a_hang_up_in_the_middle_of_an_upload_leaves_nothing() {
    let (root, phone, server) = ready("hangup");
    let message = FilesClientMsg::Write { dir: text(&root), name: "a.bin".into(), len: 1000, mode: WriteMode::New };
    write_control(&mut &phone, &message).unwrap();
    write_frame(&mut &phone, FrameKind::Media, 0, b"part of it").unwrap();
    drop(phone);
    assert!(server.join().unwrap().is_err());
    assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
    let _ = fs::remove_dir_all(&root);
}

/// 内容比说好的长时数据已经对不齐，断开。
#[test]
fn more_bytes_than_announced_hang_up() {
    let (root, phone, _) = ready("longer");
    let message = FilesClientMsg::Write { dir: text(&root), name: "a".into(), len: 4, mode: WriteMode::New };
    write_control(&mut &phone, &message).unwrap();
    write_frame(&mut &phone, FrameKind::Media, 0, b"too long").unwrap();
    assert!(read(&phone).unwrap().is_none());
    assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn create_and_rename() {
    let (root, phone, _) = ready("ops");
    let dir = text(&root);
    assert_eq!(
        ask(&phone, &FilesClientMsg::Create { dir: dir.clone(), name: "docs".into(), is_dir: true }),
        FilesHostMsg::Done
    );
    assert_eq!(
        ask(&phone, &FilesClientMsg::Create { dir: dir.clone(), name: "a.txt".into(), is_dir: false }),
        FilesHostMsg::Done
    );
    assert!(root.join("docs").is_dir() && root.join("a.txt").is_file());
    let again = ask(&phone, &FilesClientMsg::Create { dir: dir.clone(), name: "docs".into(), is_dir: true });
    assert_eq!(kind(again), FailureKind::Exists);
    let nested = ask(&phone, &FilesClientMsg::Create { dir, name: "x/y".into(), is_dir: true });
    assert_eq!(kind(nested), FailureKind::BadName);
    let from = text(&root.join("a.txt"));
    assert_eq!(ask(&phone, &FilesClientMsg::Rename { path: from, name: "b.txt".into() }), FilesHostMsg::Done);
    assert!(root.join("b.txt").is_file() && !root.join("a.txt").exists());
    let taken = ask(&phone, &FilesClientMsg::Rename { path: text(&root.join("b.txt")), name: "docs".into() });
    assert_eq!(kind(taken), FailureKind::Exists);
    let away = ask(&phone, &FilesClientMsg::Rename { path: text(&root.join("b.txt")), name: "../b.txt".into() });
    assert_eq!(kind(away), FailureKind::BadName);
    let _ = fs::remove_dir_all(&root);
}

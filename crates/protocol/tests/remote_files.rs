//! 手机管理电脑上的文件的线上格式对着 `tests/fixtures/remote_files` 里的样例：手机端的测试读同一批文件。
//! 测试失败时先看是不是改了线上格式，要改回来，不要改样例。

use std::path::Path;

use runode_protocol::remote_files::{
    FILES_VERSION, FailureKind, FileEntry, FileVersion, FilesClientMsg, FilesHostMsg, WriteMode,
};
use serde::{Serialize, de::DeserializeOwned};

/// 样例读成 `expected`，`expected` 写出来和样例逐字节一样。
fn matches<T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug>(name: &str, expected: &T) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/remote_files").join(name);
    let text = std::fs::read_to_string(&path).unwrap_or_else(|err| panic!("{}: {err}", path.display()));
    let text = text.trim_end_matches('\n');
    let read: T = serde_json::from_str(text).unwrap_or_else(|err| panic!("{name}: {err}"));
    assert_eq!(&read, expected, "{name}");
    assert_eq!(serde_json::to_string(expected).unwrap(), text, "{name}");
}

const VERSION: FileVersion = FileVersion { size: 1234, modified_ms: 1_765_432_100_000 };

#[test]
fn client_messages_match_the_fixtures() {
    matches("files_hello.json", &FilesClientMsg::FilesHello { version: FILES_VERSION });
    matches("list.json", &FilesClientMsg::List { path: Some("/Users/ethan/项目".into()) });
    matches("list_home.json", &FilesClientMsg::List { path: None });
    matches("read.json", &FilesClientMsg::Read { path: "/Users/ethan/项目/README.md".into(), max: 1_048_576 });
    matches(
        "write_new.json",
        &FilesClientMsg::Write {
            dir: "/Users/ethan/项目".into(),
            name: "照片.jpg".into(),
            len: 245_760,
            mode: WriteMode::New,
        },
    );
    matches(
        "write_replace.json",
        &FilesClientMsg::Write { dir: "/Users/ethan".into(), name: "a.txt".into(), len: 3, mode: WriteMode::Replace },
    );
    matches(
        "write_edit.json",
        &FilesClientMsg::Write {
            dir: "/Users/ethan/项目".into(),
            name: "README.md".into(),
            len: 1240,
            mode: WriteMode::Edit { version: VERSION },
        },
    );
    matches(
        "create.json",
        &FilesClientMsg::Create { dir: "/Users/ethan/项目".into(), name: "docs".into(), is_dir: true },
    );
    matches("rename.json", &FilesClientMsg::Rename { path: "/Users/ethan/项目/a.txt".into(), name: "b.txt".into() });
    matches("trash.json", &FilesClientMsg::Trash { path: "/Users/ethan/项目/b.txt".into() });
}

#[test]
fn host_messages_match_the_fixtures() {
    matches("ready.json", &FilesHostMsg::Ready);
    matches("incompatible.json", &FilesHostMsg::Incompatible { version: 1 });
    matches(
        "listing.json",
        &FilesHostMsg::Listing {
            path: "/Users/ethan/项目".into(),
            parent: Some("/Users/ethan".into()),
            entries: vec![
                FileEntry {
                    name: "src".into(),
                    path: "/Users/ethan/项目/src".into(),
                    is_dir: true,
                    size: 0,
                    modified_ms: 1_765_432_000_000,
                },
                FileEntry {
                    name: "README.md".into(),
                    path: "/Users/ethan/项目/README.md".into(),
                    is_dir: false,
                    size: 1234,
                    modified_ms: 1_765_432_100_000,
                },
            ],
            truncated: false,
        },
    );
    matches(
        "listing_root.json",
        &FilesHostMsg::Listing { path: "/".into(), parent: None, entries: Vec::new(), truncated: true },
    );
    matches("content.json", &FilesHostMsg::Content { len: 1234, size: 1234, version: VERSION });
    matches("written.json", &FilesHostMsg::Written { version: VERSION });
    matches("done.json", &FilesHostMsg::Done);
    matches(
        "failed_changed.json",
        &FilesHostMsg::Failed { kind: FailureKind::Changed, message: "the file changed since it was read".into() },
    );
}

/// 新的一方加的失败种类，旧的一方读成 `Unknown`。
#[test]
fn a_future_failure_kind_reads_as_unknown() {
    let text = r#"{"type":"failed","kind":"quota_exceeded","message":"something new"}"#;
    let read: FilesHostMsg = serde_json::from_str(text).unwrap();
    assert_eq!(read, FilesHostMsg::Failed { kind: FailureKind::Unknown, message: "something new".into() });
}

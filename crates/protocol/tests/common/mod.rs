//! 拿样例核对线上格式的几个测试共用的读法。

use std::{fmt::Debug, path::Path};

use serde::{Serialize, de::DeserializeOwned};

/// 样例文件的内容，去掉结尾的换行。样例放在 `tests/fixtures` 下和测试程序同名的目录里。
pub fn fixture(name: &str) -> String {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let path = fixtures.join(env!("CARGO_CRATE_NAME")).join(name);
    let text = std::fs::read_to_string(&path).unwrap_or_else(|err| panic!("{}: {err}", path.display()));
    text.trim_end_matches('\n').to_owned()
}

/// 样例读成 `expected`，`expected` 写出来和样例逐字节一样。
pub fn matches<T: Serialize + DeserializeOwned + PartialEq + Debug>(name: &str, expected: &T) {
    let text = fixture(name);
    let read: T = serde_json::from_str(&text).unwrap_or_else(|err| panic!("{name}: {err}"));
    assert_eq!(&read, expected, "{name}");
    assert_eq!(serde_json::to_string(expected).unwrap(), text, "{name}");
}

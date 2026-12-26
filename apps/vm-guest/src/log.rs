//! 日志。自己的话写到控制台，外面收进它的日志文件；dockerd 和 k3s 的话多，写进数据盘上有上限的文件。

use std::{
    collections::VecDeque,
    fs::{self, File},
    io::{BufRead, BufReader, Read, Write},
    path::PathBuf,
    sync::{Arc, Mutex},
    thread,
};

/// 一个日志文件最大多少字节，满了改名成 `.old`、从头写。
const FILE_LIMIT: u64 = 4 << 20;

/// 出错时拿给外面看的最后几行：起不来的原因总在最后。
const TAIL: usize = 3;

/// 往控制台写一行。
pub fn say(text: impl std::fmt::Display) {
    // 控制台写不进去时没有别处可说。
    let _ = writeln!(std::io::stderr(), "runode: {text}");
}

/// 一个服务最后说的几行。
#[derive(Clone, Default)]
pub struct Tail(Arc<Mutex<VecDeque<String>>>);

impl Tail {
    pub fn text(&self) -> String {
        self.lock().iter().map(String::as_str).collect::<Vec<_>>().join("\n")
    }

    fn push(&self, line: String) {
        let mut lines = self.lock();
        if lines.len() == TAIL {
            lines.pop_front();
        }
        lines.push_back(line);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, VecDeque<String>> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// 把 `output` 一行行抄进 `path`，直到它关上；最后几行另外留着。
pub fn copy_to(path: PathBuf, output: impl Read + Send + 'static) -> Tail {
    let tail = Tail::default();
    let kept = tail.clone();
    thread::spawn(move || {
        let mut file = File::options().create(true).append(true).open(&path).ok();
        let mut written = file.as_ref().and_then(|file| file.metadata().ok()).map_or(0, |meta| meta.len());
        for line in BufReader::new(output).split(b'\n').map_while(Result::ok) {
            if written > FILE_LIMIT {
                let _ = fs::rename(&path, path.with_extension("log.old"));
                file = File::create(&path).ok();
                written = 0;
            }
            if let Some(file) = &mut file {
                // 盘满了也要接着读：没人读的管道会把服务堵住。
                let _ = file.write_all(&[&line[..], b"\n"].concat());
            }
            written += line.len() as u64 + 1;
            kept.push(String::from_utf8_lossy(&line).into_owned());
        }
    });
    tail
}

//! 手机管理这台电脑上的文件（`runode_protocol::remote_files`）：远程访问门禁过了的连接接到宿主所在的进程里，
//! 一个请求一个请求地办。列目录、新建、改名、移到废纸篓用 `runode_files`；文件的内容一块块地读、一块块地写，
//! 多大的文件都不整个读进内存，只有存改过的文本（不超过 `MAX_EDIT_BYTES`）整个收下再经
//! `runode_paths::replace_file` 换上，文件的权限和符号链接才都照旧。

use std::{
    fs,
    io::{self, Read as _, Write as _},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context as _, bail};
use runode_files::ops::{self, OpError};
use runode_protocol::{
    Frame, FrameKind, read_frame_limited,
    remote_files::{
        FILES_VERSION, FailureKind, FileEntry, FileVersion, FilesClientMsg, FilesHostMsg, MAX_EDIT_BYTES,
        MAX_FILES_FRAME, MAX_LISTING, MAX_WRITE_BYTES, WriteMode,
    },
    write_control, write_frame,
};

use crate::host_client::UnixStream;

/// 给远程访问的一条新连接，另一头由后台线程按 `runode_protocol::remote_files` 应答。
pub fn connect() -> io::Result<UnixStream> {
    let (ours, theirs) = runode_host::socket_pair()?;
    thread::Builder::new().name("remote-files".into()).spawn(move || {
        let dirs = runode_paths::Dirs::from_env();
        let places = Places { home: dirs.home.clone(), home_trash: dirs.trash_dir() };
        if let Err(err) = serve_in(&ours, &places) {
            tracing::debug!("remote files ended: {err:#}");
        }
    })?;
    Ok(theirs)
}

/// 这台电脑上的几个位置：没给路径时列的家目录、Linux 上家目录的回收站（`runode_files::ops::trash` 的
/// `home_trash`）。
struct Places {
    home: Option<PathBuf>,
    home_trash: Option<PathBuf>,
}

/// 在 `stream` 上办手机的请求。对面断开时正常返回；对面不合规矩（帧不对、内容比说好的长）、读文件读到一半
/// 凑不够说好的字节时返回错误，连接随之断开。
fn serve_in(stream: &UnixStream, places: &Places) -> anyhow::Result<()> {
    let hello = read(stream)?.context("the phone hung up before its hello")?;
    match control(&hello)? {
        FilesClientMsg::FilesHello { version } if version == FILES_VERSION => {}
        FilesClientMsg::FilesHello { .. } => {
            return send(stream, &FilesHostMsg::Incompatible { version: FILES_VERSION });
        }
        other => bail!("expected a files hello, got {other:?}"),
    }
    send(stream, &FilesHostMsg::Ready)?;
    while let Some(frame) = read(stream)? {
        let reply = match control(&frame)? {
            FilesClientMsg::FilesHello { .. } => bail!("a second files hello"),
            FilesClientMsg::List { path } => list(path.map(PathBuf::from).or_else(|| places.home.clone())),
            FilesClientMsg::Read { path, max } => {
                read_file(stream, Path::new(&path), max)?;
                continue;
            }
            FilesClientMsg::Write { dir, name, len, mode } => write_file(stream, Path::new(&dir), &name, len, mode)?,
            FilesClientMsg::Create { dir, name, is_dir } => match ops::child_name(Path::new(&dir), &name) {
                Some(path) => done(ops::create(&path, is_dir)),
                None => bad_name(&name),
            },
            FilesClientMsg::Rename { path, name } => rename(Path::new(&path), &name),
            FilesClientMsg::Trash { path } => done(ops::trash(Path::new(&path), places.home_trash.as_deref())),
        };
        send(stream, &reply)?;
    }
    Ok(())
}

/// 列目录 `path`；没有家目录又没给路径时为空。
fn list(path: Option<PathBuf>) -> FilesHostMsg {
    let Some(path) = path else {
        return failure(FailureKind::NotFound, "the home directory is not known".into());
    };
    let path = match runode_host::canonicalize(&path) {
        Ok(path) if path.is_dir() => path,
        Ok(path) => return failure(FailureKind::Other, format!("{} is not a directory", path.display())),
        Err(err) => return failed(&err),
    };
    let Some(mut read) = runode_files::read_dir(&path) else {
        return failed(&fs::read_dir(&path).err().unwrap_or_else(|| io::Error::other("cannot read the directory")));
    };
    read.retain(|entry| entry.name.to_str().is_some());
    let truncated = read.len() > MAX_LISTING;
    read.truncate(MAX_LISTING);
    let entries = read
        .into_iter()
        .filter_map(|entry| {
            let name = entry.name.into_string().ok()?;
            let child = path.join(&name);
            let meta = fs::metadata(&child).ok();
            let size = meta.as_ref().filter(|_| !entry.is_dir).map_or(0, fs::Metadata::len);
            let modified_ms = meta.as_ref().and_then(|meta| meta.modified().ok()).map_or(0, millis);
            Some(FileEntry { name, path: text(&child), is_dir: entry.is_dir, size, modified_ms })
        })
        .collect();
    FilesHostMsg::Listing { path: text(&path), parent: path.parent().map(text), entries, truncated }
}

/// 回 `Read`：`Content` 之后把文件的前 `max` 个字节一帧帧发过去。打不开时回 `Failed`；读到一半文件变短了、
/// 凑不够说好的字节时返回错误，连接随之断开。
fn read_file(stream: &UnixStream, path: &Path, max: u64) -> anyhow::Result<()> {
    let opened = runode_files::open_regular(path).and_then(|file| {
        let meta = file.metadata()?;
        Ok((file, version(&meta)))
    });
    let (file, version) = match opened {
        Ok(opened) => opened,
        Err(err) => return send(stream, &failed(&err)),
    };
    let len = version.size.min(max);
    send(stream, &FilesHostMsg::Content { len, size: version.size, version })?;
    let mut input = file.take(len);
    let mut buffer = vec![0; MAX_FILES_FRAME as usize];
    let mut sent = 0;
    while sent < len {
        let count = input.read(&mut buffer)?;
        if count == 0 {
            bail!("{} got shorter while being read", path.display());
        }
        write_frame(&mut &*stream, FrameKind::Media, 0, &buffer[..count])?;
        sent += count as u64;
    }
    Ok(())
}

/// 收随 `Write` 而来的 `len` 字节，写成 `dir` 下的 `name`，回给手机的结果。办不了时照样读完这些字节，连接还能
/// 接着用；对面不合规矩时返回错误，写了一半的文件删掉。
fn write_file(stream: &UnixStream, dir: &Path, name: &str, len: u64, mode: WriteMode) -> anyhow::Result<FilesHostMsg> {
    let limit = if matches!(mode, WriteMode::Edit { .. }) { MAX_EDIT_BYTES } else { MAX_WRITE_BYTES };
    let mut sink = if len > limit {
        Sink::Failed(failure(FailureKind::TooLarge, format!("the file is larger than {} MiB", limit >> 20)))
    } else {
        match ops::child_name(dir, name) {
            None => Sink::Failed(bad_name(name)),
            Some(path) if matches!(mode, WriteMode::Edit { .. }) => Sink::Memory(path, Vec::new()),
            // 收完换上前还要再看一次，这里先看是为了不白收一个大文件。
            Some(path) if mode == WriteMode::New && fs::symlink_metadata(&path).is_ok() => {
                Sink::Failed(failed(&io::ErrorKind::AlreadyExists.into()))
            }
            Some(path) => match Part::create(path) {
                Ok(part) => Sink::Part(part),
                Err(err) => Sink::Failed(failed(&err)),
            },
        }
    };
    let mut received = 0;
    while received < len {
        let frame = read(stream)?.context("the phone hung up in the middle of a file")?;
        if frame.kind != FrameKind::Media {
            bail!("unexpected {:?} frame in the middle of a file", frame.kind);
        }
        received += frame.payload.len() as u64;
        if received > len {
            bail!("the file is longer than the {len} bytes announced");
        }
        sink.take(&frame.payload);
    }
    Ok(sink.finish(mode))
}

/// 收到的字节去哪。
enum Sink {
    /// 存改过的文本：整个收下再换上。
    Memory(PathBuf, Vec<u8>),
    /// 上传：写进旁边的临时文件，收完再换上。
    Part(Part),
    /// 办不了，余下的字节读了扔掉，收完回这条。
    Failed(FilesHostMsg),
}

impl Sink {
    fn take(&mut self, bytes: &[u8]) {
        match self {
            Self::Memory(_, content) => content.extend_from_slice(bytes),
            Self::Part(part) => {
                if let Err(err) = part.file.write_all(bytes) {
                    *self = Self::Failed(failed(&err));
                }
            }
            Self::Failed(_) => {}
        }
    }

    fn finish(self, mode: WriteMode) -> FilesHostMsg {
        let (path, written) = match (self, mode) {
            (Self::Failed(reply), _) => return reply,
            (Self::Memory(path, content), WriteMode::Edit { version: read }) => {
                match fs::metadata(&path) {
                    Ok(meta) if version(&meta) == read => {}
                    Ok(_) => return failure(FailureKind::Changed, "the file changed since it was read".into()),
                    Err(err) => return failed(&err),
                }
                let written = runode_paths::replace_file(&path, &content);
                (path, written)
            }
            (Self::Part(part), WriteMode::Replace) => part.keep(false),
            (Self::Part(part), _) => part.keep(true),
            (Self::Memory(path, _), _) => unreachable!("only edits collect {} in memory", path.display()),
        };
        match written.and_then(|()| fs::metadata(&path)) {
            Ok(meta) => FilesHostMsg::Written { version: version(&meta) },
            Err(err) => failed(&err),
        }
    }
}

/// 上传时正在写的临时文件，在目标的同一目录里，收完改名换上。没 `keep` 就丢掉时删掉。
struct Part {
    path: PathBuf,
    temp: PathBuf,
    file: fs::File,
    kept: bool,
}

impl Part {
    fn create(path: PathBuf) -> io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let temp = path.with_file_name(format!(".{name}.{}.{id}.part", std::process::id()));
        let file = fs::OpenOptions::new().write(true).create_new(true).open(&temp)?;
        Ok(Self { path, temp, file, kept: false })
    }

    /// 换上去，交回写成的路径和结果；`new` 时目标已经有了就不换，报 `AlreadyExists`。
    fn keep(mut self, new: bool) -> (PathBuf, io::Result<()>) {
        let path = self.path.clone();
        let result = self.file.sync_all().and_then(|()| {
            if new && fs::symlink_metadata(&path).is_ok() {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
            fs::rename(&self.temp, &path)
        });
        self.kept = result.is_ok();
        (path, result)
    }
}

impl Drop for Part {
    fn drop(&mut self) {
        if !self.kept {
            let _ = fs::remove_file(&self.temp);
        }
    }
}

/// 把 `path` 改名成同一目录下的 `name`。
fn rename(path: &Path, name: &str) -> FilesHostMsg {
    let Some(dir) = path.parent() else {
        return failure(FailureKind::Other, format!("{} has no parent directory", path.display()));
    };
    match ops::child_name(dir, name) {
        Some(to) => done(ops::rename(path, &to)),
        None => bad_name(name),
    }
}

fn done(result: Result<(), OpError>) -> FilesHostMsg {
    match result {
        Ok(()) => FilesHostMsg::Done,
        Err(OpError::Exists) => failure(FailureKind::Exists, "a file with that name already exists".into()),
        Err(OpError::Io(err)) => failed(&err),
        Err(err @ (OpError::IntoItself | OpError::NewlineInName)) => failure(FailureKind::Other, format!("{err:?}")),
    }
}

fn failed(err: &io::Error) -> FilesHostMsg {
    let kind = match err.kind() {
        io::ErrorKind::NotFound => FailureKind::NotFound,
        io::ErrorKind::AlreadyExists => FailureKind::Exists,
        _ => FailureKind::Other,
    };
    failure(kind, err.to_string())
}

fn bad_name(name: &str) -> FilesHostMsg {
    failure(FailureKind::BadName, format!("{name:?} is not a valid file name"))
}

fn failure(kind: FailureKind, message: String) -> FilesHostMsg {
    FilesHostMsg::Failed { kind, message }
}

fn version(meta: &fs::Metadata) -> FileVersion {
    FileVersion { size: meta.len(), modified_ms: meta.modified().map_or(0, millis) }
}

fn millis(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH).map_or(0, |since| since.as_millis() as u64)
}

/// 路径交给手机的写法：不是 UTF-8 的字节换成替换字符。
fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// 读一帧；对面断开时为 `None`。
fn read(stream: &UnixStream) -> anyhow::Result<Option<Frame>> {
    Ok(read_frame_limited(&mut &*stream, MAX_FILES_FRAME)?)
}

fn control(frame: &Frame) -> anyhow::Result<FilesClientMsg> {
    if frame.kind != FrameKind::Control {
        bail!("expected a control frame, got {:?}", frame.kind);
    }
    Ok(frame.message()?)
}

fn send(stream: &UnixStream, message: &FilesHostMsg) -> anyhow::Result<()> {
    Ok(write_control(&mut &*stream, message)?)
}

#[cfg(test)]
mod tests;

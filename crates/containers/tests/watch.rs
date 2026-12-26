//! 等变化：对着一个假的 docker，它把自己的进程号写进 `pid`，然后把写进 `events` 的每一行打印出来。

#![cfg(unix)]

use std::{
    fs,
    io::Write as _,
    os::unix::fs::PermissionsExt as _,
    thread,
    time::{Duration, Instant},
};

use runode_containers::{set_path, watch, watching};
use runode_types::container::{EngineId, EngineKind, ResourceKind};

#[test]
fn watches_until_nobody_asks() {
    let dir = std::env::temp_dir().join(format!("runode-containers-watch-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let (docker, events, pid) = (dir.join("docker"), dir.join("events"), dir.join("pid"));
    fs::write(&events, "").unwrap();
    let script =
        format!("#!/bin/sh\necho $$ > '{}'\nexec /usr/bin/tail -f -n +1 '{}'\n", pid.display(), events.display());
    fs::write(&docker, script).unwrap();
    fs::set_permissions(&docker, fs::Permissions::from_mode(0o755)).unwrap();
    set_path(dir.clone().into_os_string());

    let engine = EngineId { kind: EngineKind::Docker, context: "test".into() };
    let ask = |seen| watch(&engine, ResourceKind::Containers, seen).unwrap();
    let first = ask(None);
    assert!(watching());

    let happen = |event: &str| writeln!(fs::OpenOptions::new().append(true).open(&events).unwrap(), "{event}").unwrap();
    let asked = Instant::now();
    let second = thread::scope(|scope| {
        let waiting = scope.spawn(|| ask(Some(first)));
        // `docker exec` 的事件不算变化。
        happen("exec_start: sh");
        thread::sleep(Duration::from_millis(500));
        assert!(!waiting.is_finished());
        happen("start");
        waiting.join().unwrap()
    });
    assert_ne!(first, second);
    assert!(asked.elapsed() < Duration::from_secs(10), "{:?}", asked.elapsed());

    let deadline = Instant::now() + Duration::from_secs(20);
    while watching() {
        assert!(Instant::now() < deadline, "still watching");
        thread::sleep(Duration::from_millis(100));
    }
    let pid = fs::read_to_string(&pid).unwrap();
    let alive = std::process::Command::new("/bin/kill").args(["-0", pid.trim()]).output().unwrap().status.success();
    assert!(!alive, "docker {pid} outlived the watch");
    fs::remove_dir_all(&dir).unwrap();
}

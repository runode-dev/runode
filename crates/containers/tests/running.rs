//! 有没有容器在跑：对着一个假的 docker，它列出写在 `contexts` 里的 context，把问了哪个 context 记进 `asked`，
//! 这个 context 有同名的文件时打印文件里的容器编号。

#![cfg(unix)]

use std::{
    fs,
    os::unix::fs::{PermissionsExt as _, symlink},
};

use runode_containers::{any_running, is_container_process, set_path};

#[test]
fn only_engines_on_this_computer_are_asked() {
    let dir = std::env::temp_dir().join(format!("runode-containers-running-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let docker = dir.join("docker");
    let script = format!(
        "#!/bin/sh\ncd '{}'\n[ \"$1\" = context ] && exec /bin/cat contexts\n\
         echo \"$2\" >> asked\n[ ! -f \"$2\" ] || exec /bin/cat \"$2\"\n",
        dir.display()
    );
    fs::write(&docker, script).unwrap();
    fs::set_permissions(&docker, fs::Permissions::from_mode(0o755)).unwrap();
    for socket in ["own.sock", "other.sock"] {
        fs::write(dir.join(socket), "").unwrap();
        symlink(dir.join(socket), dir.join(format!("link-to-{socket}"))).unwrap();
    }
    let unix = |socket: &str| format!("unix://{}", dir.join(socket).display());
    let contexts = [
        ("default", unix("link-to-own.sock")),
        ("far", "ssh://root@build.example".into()),
        ("gone", unix("gone.sock")),
        ("orbstack", unix("other.sock")),
        ("own", unix("own.sock")),
        ("same", unix("link-to-other.sock")),
    ];
    let line = |(name, endpoint): &(&str, String)| {
        format!("{{\"Current\":false,\"DockerEndpoint\":\"{endpoint}\",\"Name\":\"{name}\"}}\n")
    };
    fs::write(dir.join("contexts"), contexts.iter().map(line).collect::<String>()).unwrap();
    set_path(dir.clone().into_os_string());

    let own = fs::canonicalize(dir.join("own.sock")).unwrap();
    assert!(!any_running(|socket| socket == own));
    assert_eq!(fs::read_to_string(dir.join("asked")).unwrap(), "orbstack\n");
    fs::write(dir.join("orbstack"), "3f1c0a9b7d52\n").unwrap();
    assert!(any_running(|socket| socket == own));
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn containers_have_a_process_that_watches_them() {
    let is_container = |line: &str| is_container_process(&line.split_whitespace().collect::<Vec<_>>());
    for line in [
        "/usr/bin/containerd-shim-runc-v2 -namespace moby -id 3f1c0a9b7d52 -address /run/containerd/containerd.sock",
        "/var/lib/rancher/k3s/data/current/bin/containerd-shim-runc-v2 -namespace k8s.io -id 9b7d -address /run/k3s/containerd/containerd.sock",
        "containerd-shim -namespace moby",
        "/usr/bin/conmon --api-version 1 -c 3f1c0a9b7d52",
    ] {
        assert!(is_container(line), "{line}");
    }
    for line in ["", "/usr/bin/containerd", "/usr/bin/dockerd -H fd://", "grep containerd-shim"] {
        assert!(!is_container(line), "{line}");
    }
}

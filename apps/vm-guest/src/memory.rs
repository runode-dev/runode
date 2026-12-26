//! 内存：虚拟机碰过的内存，外面要到关机才收得回来，所以少碰新的。

use std::{fs, thread, time::Duration};

use crate::log::say;

/// 缓存占到总内存的几分之一就收回一些。磁盘文件在外面另有系统的缓存，再读一次也不慢。
const CACHE_SHARE: u64 = 4;

/// 缓存在变时隔多久看一次；不变时用后一个。盘一秒能写几个 GB，看得慢了缓存早就涨上去了。
const BUSY: Duration = Duration::from_millis(50);
const QUIET: Duration = Duration::from_millis(200);

/// 一直看着文件缓存，多了就收回。
pub fn bound_cache() {
    thread::spawn(|| {
        let mut before = 0;
        loop {
            let Some((total, cached)) = fs::read_to_string("/proc/meminfo").ok().as_deref().and_then(sizes) else {
                say("cannot read how much memory is in use");
                return;
            };
            let limit = total / CACHE_SHARE;
            if cached > limit {
                // 收不够数会报错，下一轮再收。
                let _ = fs::write("/sys/fs/cgroup/memory.reclaim", format!("{}K", cached - limit + limit / 4));
            }
            thread::sleep(if cached.abs_diff(before) > limit / 64 { BUSY } else { QUIET });
            before = cached;
        }
    });
}

/// 总内存和收得回来的文件缓存，KB。
fn sizes(meminfo: &str) -> Option<(u64, u64)> {
    let size = |name: &str| -> Option<u64> {
        let line = meminfo.lines().find_map(|line| line.strip_prefix(name)?.strip_prefix(':'))?;
        line.trim().trim_end_matches(" kB").parse().ok()
    };
    Some((size("MemTotal")?, size("Active(file)")? + size("Inactive(file)")?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_sizes() {
        let meminfo =
            "MemTotal:        8121824 kB\nMemFree: 1 kB\nActive(file):       12 kB\nInactive(file):   540 kB\n";
        assert_eq!(sizes(meminfo), Some((8_121_824, 552)));
        assert_eq!(sizes("MemTotal: 1 kB\n"), None);
    }
}

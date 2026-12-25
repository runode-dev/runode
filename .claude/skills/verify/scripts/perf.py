"""量沙盒宿主的性能：命令行往返、终端大量输出、空闲 CPU、反复开关终端后的内存。超过上限时退出码为 1。

用法：perf.py RUNODE SANDBOX，宿主要已经在 SANDBOX 里跑着，进程号在环境变量 HOST_PID。
或者 perf.py app RESULT：核对 RESULT 里量好的开窗时间、内存和空闲耗电（JSON）。
"""

import json
import os
import subprocess
import sys
import time

# 上限在 MACHINE 上按 local profile 量，留了余量；别的机型只打印，不判。
MACHINE = "Mac17,6"
HOST_LIMITS = {"list ms": 30, "output s": 4.5, "idle cpu %": 1.0, "growth MB": 8}
APP_LIMITS = {
    "cli help ms": 40,
    "window ms": 900,
    "peak MB": 320,
    "stable MB": 90,
    "idle cpu %": 1.0,
    "idle wakeups /s": 5,
}


def report(figures, limits):
    machine = subprocess.check_output(["sysctl", "-n", "hw.model"], text=True).strip()
    over = False
    for name, value in figures.items():
        limit = limits.get(name) if machine == MACHINE else None
        bad = limit is not None and value > limit
        over |= bad
        print(f"{'FAIL' if bad else 'ok  '} {name:<22}{value:>9.2f}  {f'上限 {limit}' if limit is not None else '没有上限'}")
    sys.exit(1 if over else 0)


def host(binary, sandbox):
    env = {k: v for k, v in os.environ.items() if not k.startswith(("RUNODE_", "XDG_")) and k != "ZDOTDIR"}
    env["HOME"] = sandbox
    pid = os.environ["HOST_PID"]

    def rn(*args):
        done = subprocess.run([binary, *args], env=env, capture_output=True, text=True)
        if done.returncode:
            sys.exit(f"runode {' '.join(args)} 失败（{done.returncode}）：{done.stderr}")
        return done.stdout.strip()

    def fastest(rounds, run):
        times = []
        for _ in range(rounds):
            start = time.perf_counter()
            run()
            times.append(time.perf_counter() - start)
        return min(times)

    def cpu_seconds():
        # ps 的 TIME 是「分:秒.百分秒」。
        minutes, seconds = subprocess.check_output(["ps", "-o", "time=", "-p", pid], text=True).strip().rsplit(":", 1)
        return sum(int(part) * 60 ** (i + 1) for i, part in enumerate(reversed(minutes.split(":")))) + float(seconds)

    def footprint_mb():
        out = os.path.join(sandbox, "footprint.json")
        subprocess.run(["/usr/bin/footprint", "-p", pid, "-j", out], check=True, stdout=subprocess.DEVNULL)
        with open(out) as f:
            return json.load(f)["processes"][0]["auxiliary"]["phys_footprint"] / 2**20

    def terminal():
        id = rn("open", "--cwd", sandbox)
        rn("wait", id, "--for", "quiet", "1", "--timeout", "15")
        return id

    figures = {"list ms": fastest(20, lambda: rn("list")) * 1000}
    # 行数要多到滚动缓冲早就写满，量的是持续收、解析和丢旧行的速度。
    id = terminal()
    figures["output s"] = fastest(3, lambda: rn("send", id, "seq 1 2000000", "--enter", "--wait", "--timeout", "60"))
    rn("kill", id)

    def churn():
        ids = [rn("open", "--cwd", sandbox) for _ in range(10)]
        for id in ids:
            rn("wait", id, "--for", "quiet", "1", "--timeout", "15")
            rn("send", id, "seq 1 20000", "--enter", "--wait", "--timeout", "15")
        for id in ids:
            rn("kill", id)
        time.sleep(2)

    # 第一轮把分配器和缓存撑到平常的大小，之后再涨的才算漏。
    churn()
    before = footprint_mb()
    churn()
    churn()
    figures["growth MB"] = footprint_mb() - before
    start = cpu_seconds()
    time.sleep(5)
    figures["idle cpu %"] = (cpu_seconds() - start) / 5 * 100
    report(figures, HOST_LIMITS)


def app(file):
    with open(file) as f:
        result = json.load(f)
    report(
        {
            "cli help ms": result["cli_help_ms"]["median"],
            "window ms": result["window_second_ms"]["median"],
            "peak MB": result["footprint_peak_bytes"]["median"] / 2**20,
            "stable MB": result["footprint_stable_bytes"]["phys_footprint"]["median"] / 2**20,
            "idle cpu %": result["idle_cpu_percent"]["median"],
            "idle wakeups /s": result["idle_wakeups_per_s"]["median"],
        },
        APP_LIMITS,
    )


if sys.argv[1] == "app":
    app(sys.argv[2])
else:
    host(sys.argv[1], sys.argv[2])

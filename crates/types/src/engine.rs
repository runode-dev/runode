//! runode 自带的 Docker 引擎：设置、现在怎么样，以及能吩咐它的事。

use serde::{Deserialize, Serialize};

/// 自带引擎的 docker context 和 kubeconfig 里 context 的名字，开发版和装好的版本分开。
pub const CONTEXT: &str = if cfg!(debug_assertions) { "runode-dev" } else { "runode" };

/// k3s 的接口在这台电脑上的端口。不用平常的 6443：别的工具起的集群多半占着。
pub const KUBERNETES_PORT: u16 = if cfg!(debug_assertions) { 26444 } else { 26443 };

/// 容器的本地域名都在这个域名下，只在这台电脑上解析得到。
pub const DOMAIN: &str = "runode.local";

/// 自带引擎的设置。`idle_minutes` 和 `kubernetes` 改了马上起作用，别的等引擎下次启动。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngineSettings {
    /// 最多用几个核。
    pub cpus: u32,
    /// 最多用多少内存，GB。
    pub memory: u32,
    /// 镜像、容器和卷最多占多少磁盘，GB。
    pub disk: u32,
    /// 没有容器在跑、也没人连着，满这么多分钟就停下；0 是一直开着。
    pub idle_minutes: u32,
    /// 开着 k3s。
    pub kubernetes: bool,
}

impl EngineSettings {
    /// 用户没改过时的设置，`cpus`、`memory`（GB）是这台电脑有的。
    pub fn for_computer(cpus: u32, memory: u32) -> Self {
        Self { cpus, memory: (memory / 2).clamp(1, 8), disk: 128, idle_minutes: 5, kubernetes: false }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EnginePhase {
    #[default]
    Off,
    /// 在下载要用的文件，或者在启动。
    Starting,
    On,
    Stopping,
}

/// 自带的引擎现在怎么样。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EngineStatus {
    pub phase: EnginePhase,
    /// 在下载时，已经下了多少。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub download: Option<Download>,
    /// 用户的容器有几个在跑，k3s 自己的不算。
    pub containers: u32,
    /// k3s 能连了。
    pub kubernetes: bool,
    /// 容器和服务要开、这台电脑上却开不了的端口。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub refused: Vec<RefusedPort>,
    /// 在跑的容器的本地域名，按域名排好；一个容器可以有几个。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sites: Vec<Site>,
    /// 没启动起来、自己停了，或者里面的 docker 退出了的原因。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    /// k3s 起不来的原因。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kubernetes_problem: Option<String>,
    /// 用户的 docker 找不到它的原因。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub docker_unlinked: Option<String>,
    /// 用户的 kubectl 找不到它的 k3s 的原因。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kubectl_unlinked: Option<String>,
}

/// 下载到哪了，字节数。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Download {
    pub got: u64,
    pub total: u64,
}

/// 一个本地域名指着哪个容器。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Site {
    /// 整个域名，比如 `web.runode.local`。
    pub domain: String,
    /// 容器的完整 id。
    pub container: String,
}

/// 开不了的端口。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefusedPort {
    pub port: u16,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub udp: bool,
    /// 系统报的原因；别的程序占着它时为空。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// 没有容器开它，是本地域名要用：网页的 80 和 443，Windows 上还有解析域名的 53。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub domains: bool,
}

/// 一台电脑上自带引擎的情况。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnEngine {
    pub enabled: bool,
    pub settings: EngineSettings,
    pub status: EngineStatus,
    /// 启用还要下载多少字节，都有了时为 0。
    pub to_download: u64,
    /// 镜像、容器和卷实际占了多少字节。
    pub disk_used: u64,
    /// 磁盘上限没能缩小到这么多 GB，还是原来的大小：里面的东西装不下，这台电脑的磁盘快满了，或者缩到一半断了。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unshrunk: Option<u32>,
    /// 用户同意过 `EngineCommand::SetUpDomains`，它办的事都还在。
    #[serde(default)]
    pub domains_set_up: bool,
    /// 这台电脑有几个核、多少内存（GB），设置不能比它们大。
    pub cpus: u32,
    pub memory: u32,
}

/// 吩咐自带的引擎一件事。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case")]
pub enum EngineCommand {
    /// 启用，开始下载和启动就回话。`current` 是要不要把 docker 默认连的换成它，为空时只在原来默认连的不在了时换。
    Enable {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        current: Option<bool>,
    },
    /// 停下，不再有人连就启动；镜像、容器和设置都留着。
    Disable,
    /// 开始启动就回话。
    Start,
    /// 停掉容器再停下，停好了才回话；有人连时照样会再启动。
    Stop,
    Set {
        settings: EngineSettings,
    },
    /// 让系统信任本地域名的证书，Windows 上另外让系统解析得到这些域名；系统会弹窗请用户同意，办完才回话。
    SetUpDomains,
    /// 停用，并删掉它下载的文件和里面所有的镜像、容器和卷。
    Delete,
}

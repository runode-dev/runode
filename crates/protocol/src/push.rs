//! agent 停下来等回答时，会话所在电脑的宿主给手机推一条普通通知，标题是「<agent> 在等你回答」，副标题
//! 是会话标题和电脑名，正文是屏幕底部的问题。看板上的任务做完了（agent 干完活停下来，不是在等回答）时
//! 推另一种（`NotificationKind::TodoDone`），标题是「任务做完了」，副标题是任务标题和电脑名，没有正文。
//! agent 干完活停在空闲时推 `NotificationKind::AgentDone`，标题是「<agent> 做完了」，副标题是会话标题和电脑名，没有正文。
//! iPhone 上的通知经 Apple 的 APNs 送到，Android 上的经 Google 的 FCM（`PushService`）。这里是推送的线上
//! 格式：发给 APNs 的 payload 和请求头里要用的值、发给 FCM 的请求体，以及经中转服务发送时的请求体。
//!
//! # 流程
//!
//! 1. 手机在前台连上某台电脑时发 `ClientMsg::PushRegister`，交出推送用的凭据：自己签名打包的 iOS App
//!    交 APNs 的 device token，带中转的官方构建（iOS 和 Android 都是 `OFFICIAL_BUNDLE`）交中转服务给的句柄，
//!    没带中转的官方 iOS 构建也交 device token，没带中转的 Android 构建交 FCM 的 registration token
//!    原文。电脑记在配对设备表里，手机断开后照样能推。注销是 `token` 为空的同一条消息。这条消息只在手机经
//!    远程访问连上来时由监听方办，不到宿主那里。
//! 2. 那台电脑上有会话的 agent 停下来等回答时，电脑给每台登记过的手机发一条通知（`notify_payload`）。
//!    一次等回答只推一次，等的时候屏幕上的问题变了不再推。通知的 `apns-collapse-id` 是会话标识
//!    （`Notification::collapse_id`），同一个会话再等时新通知替掉通知中心里的旧的；`thread-id` 是电脑，
//!    同一台电脑的通知归在一组。电脑撤不回发出去的通知，答完的由手机打开 App 时自己清掉。
//! 3. 看板上的任务从进行中变成需要你、又不是在等回答（agent 干完活停下来）时，电脑同样推一条
//!    （`Notification::todo_done`），一次做完只推一次；`apns-collapse-id` 也是任务的会话标识。agent 报了
//!    没做成时推另一种（`NotificationKind::TodoFailed`，标题「任务没做成」，正文是它报的结果）。
//! 4. 不是看板任务的会话里，agent 从干活停到空闲、过了宽限期还空闲时，电脑推一条
//!    （`Notification::agent_done`），一次停下只推一次；`apns-collapse-id` 同样是会话标识。
//!
//! 官方 App 的推送经中转服务发（它持有签 APNs 请求的密钥和 FCM 的服务账号）。官方 App 拿到 device token
//! 或 FCM 的 registration token 后为每台电脑向中转服务换一个句柄（`RelayRegister`），电脑只拿得到句柄，
//! 推送时交回去（`RelayNotify`）：中转服务从句柄里解出 token 和发给谁（APNs 的哪个环境，或者 FCM），
//! 句柄只替换它时报的那台电脑（`machine`）推，泄露了也冒充不了别的电脑，按句柄限频。电脑不分平台，
//! 官方 App 交来的句柄都交给中转。自己签名打包的 iOS App 由电脑拿用户配置的密钥直连 APNs。
//!
//! 没带中转的 Android 构建交来的是 FCM registration token 原文。原文里带冒号，句柄只有 base64url 字母、
//! 没有冒号，电脑靠这一点分辨两者；电脑配了 Firebase 服务账号（`FcmServiceAccount`）时拿它直连 FCM，
//! 请求体同样是 `fcm_message`，回话同样换成 APNs 的状态（`fcm_apns_status`）。
//!
//! # 线上格式
//!
//! APNs payload 里 `aps` 的键是 APNs 规定的 kebab-case；`aps` 外面的 `machine`、`session` 由手机端读，
//! 点开通知时据此打开那个会话。时间是 Unix 秒，由调用方传入 `now`。payload 超过 `MAX_APNS_PAYLOAD`
//! 字节时先从最上面一行起删 `lines`，删完还超就缩短 `title`。
//!
//! 发给 FCM 的是只带 `data` 的消息（`fcm_message`），不用 FCM 的 `notification`：标题、副标题由 Android
//! App 按 `data` 里的字段用自己的本地化文案拼，`data` 里的值都是字符串。`data` 超过 `MAX_FCM_DATA` 字节时
//! 照 APNs payload 的规矩删减。
//!
//! 中转请求体的键是 snake_case，都带 `v`（`RELAY_VERSION`）。发给 APNs 时中转服务按请求体拼出和
//! `notify_payload` 一样的 payload、带上同样的请求头（`apns_headers`），所以请求体里的内容已经照 payload
//! 的上限删减过；发给 FCM 时按请求体拼 `fcm_message`。出错时中转服务原样带回 APNs 的 HTTP 状态和
//! `PushError`，FCM 的回话换成同样意思的 APNs 状态；句柄解不开时回 400 `BadDeviceToken`，和 `machine`
//! 对不上时回 403，限流时回 429 带 `Retry-After`。APNs 不认 device token（410、400 `BadDeviceToken`）时
//! 中转服务先换另一个 APNs 环境再发一次，两边都不认才回错：电脑收到这两种回话就删掉登记，不再自己换环境。
//!
//! 和 `remote` 一样，`tests/fixtures/push` 里存着照规格另外写出来的样例（不由这里的类型生成），两个手机端
//! 的测试读同一批文件；改格式要几边一起改。

use runode_types::session::SessionMeta;
use serde::{Deserialize, Serialize};

use crate::message::SessionId;

/// 一条推送的 payload 最多这么多字节（APNs 的上限）。
pub const MAX_APNS_PAYLOAD: usize = 4096;
/// 电脑名、标题最多留这么多个字。
pub const TEXT_LIMIT: usize = 48;
/// 屏幕上的一行最多留这么多个字。
pub const LINE_LIMIT: usize = 100;
/// 等回答时带几行屏幕底部的文字（问题）。要等于手机端的 `SessionListModel.waitingPreviewLines`，否则通知里
/// 和 App 卡片上的预览行数不同。
pub const BLOCKED_LINES: usize = 3;
/// 通知在 APNs 那里最多留这么多秒（`apns-expiration`）：手机这段时间一直连不上就不送了，等回答的事
/// 过时了。
pub const EXPIRES_AFTER: u64 = 30 * 60;
/// 中转请求体的版本（`v`）。
pub const RELAY_VERSION: u32 = 1;
/// 官方中转服务的基址，下面的接口路径接在它后面。编译时的环境变量 `RUNODE_PUSH_RELAY` 能换掉它，
/// 设成空串时是 `None`，不经中转推官方 App。
pub const RELAY_URL: Option<&str> = match option_env!("RUNODE_PUSH_RELAY") {
    Some(url) if url.is_empty() => None,
    Some(url) => Some(url),
    None => Some(OFFICIAL_RELAY),
};
/// 官方中转服务的基址。
pub const OFFICIAL_RELAY: &str = "https://push.runode.dev";
/// 换句柄：`POST`，体是 `RelayRegister`，回 200 和 `RelayHandle`。
pub const RELAY_REGISTER: &str = "/v1/register";
/// 发通知：`POST`，体是 `RelayNotify`，回 200。
pub const RELAY_NOTIFY: &str = "/v1/notify";
/// `ClientMsg::PushRegister` 的 `token`（device token、句柄，或者没带中转的 Android 构建交的 FCM
/// registration token 原文）最多这么多个字符。
pub const MAX_TOKEN_LEN: usize = 512;
/// FCM registration token 最多这么多个字符：中转把它原样封进句柄，句柄写成 base64url 后还不能超过
/// `MAX_TOKEN_LEN`，这里另外留了余量。
pub const MAX_FCM_TOKEN_LEN: usize = 320;
/// 发给 FCM 的 `data` 编成 JSON 最多这么多字节。比 FCM 的上限小一点：FCM 按自己的算法数字节，和这里
/// 编出来的 JSON 不完全一样。
pub const MAX_FCM_DATA: usize = 4000;
/// 发 FCM 的服务账号要的权限：只能发 FCM 消息。
pub const FCM_SCOPE: &str = "https://www.googleapis.com/auth/firebase.messaging";
/// 拿 JWT 换 FCM 的 access token 时的 `grant_type`，已经按表单的规矩转义过。
const GRANT_TYPE: &str = "urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Ajwt-bearer";
/// 签给 Google 的 JWT 的有效期，Google 收的最长就是一小时。
const JWT_LIFETIME: u64 = 60 * 60;
/// 官方 App 的 bundle id：登记的是它时经中转服务推送。
pub const OFFICIAL_BUNDLE: &str = "dev.runode.mobile";
/// 没有标题时 `Notification::title` 用的名字。
const UNTITLED: &str = "终端";
/// 通知的标题和副标题在手机端本地化表里的键。不知道是哪个 agent（`agent` 为空）时标题用另一个键。
const TITLE_KEY: &str = "agent.blocked.title";
const TITLE_KEY_UNNAMED: &str = "agent.blocked.title.unnamed";
const SUBTITLE_KEY: &str = "agent.blocked.body";
/// 任务做完、没做成的通知的标题，不带参数；副标题用 `SUBTITLE_KEY`。
const TODO_DONE_TITLE_KEY: &str = "todo.done.title";
const TODO_FAILED_TITLE_KEY: &str = "todo.failed.title";
/// agent 做完的通知的标题，参数是 agent 的名字；副标题用 `SUBTITLE_KEY`。
const AGENT_DONE_TITLE_KEY: &str = "agent.done.title";

/// 推给哪个 APNs 环境：App Store、TestFlight 装的是 `Production`，Xcode 直接装的是 `Development`。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApnsEnv {
    Production,
    Development,
    /// 比自己新的一方才有的环境，推不了。
    #[serde(other)]
    Unknown,
}

impl ApnsEnv {
    /// 另一个环境：登记的环境可能不对，一边不认 device token 时换这个再推一次。
    pub fn other(self) -> Self {
        if self == Self::Production { Self::Development } else { Self::Production }
    }
}

/// 推送经哪家的服务送到手机：iPhone 是 Apple 的 APNs，Android 是 Google 的 FCM。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PushService {
    #[default]
    Apns,
    Fcm,
    /// 比自己新的一方才有的服务，推不了。
    #[serde(other)]
    Unknown,
}

impl PushService {
    /// 线上不写出 APNs：只认 APNs 的一方照旧读得懂。
    pub fn is_apns(&self) -> bool {
        *self == Self::Apns
    }
}

/// 直连 APNs 给 device token `token`（十六进制）发通知的网址：走 HTTP/2，开发环境的主机名多一段 `.sandbox`。
pub fn apns_url(env: ApnsEnv, token: &str) -> String {
    let sandbox = if env == ApnsEnv::Production { "" } else { ".sandbox" };
    format!("https://api{sandbox}.push.apple.com/3/device/{token}")
}

/// 给 App `topic`（bundle id）发一条提醒的请求头，`authorization` 之外的；`expiration` 是 Unix 秒。电脑直连和
/// 中转服务发的都是这几个。
pub fn apns_headers(topic: &str, expiration: u64, collapse_id: &str) -> [(&'static str, String); 5] {
    [
        ("apns-topic", topic.to_owned()),
        ("apns-push-type", "alert".to_owned()),
        ("apns-priority", "10".to_owned()),
        ("apns-expiration", expiration.to_string()),
        ("apns-collapse-id", collapse_id.to_owned()),
    ]
}

/// APNs 的回话说不认这个 device token（410，或 400 `BadDeviceToken`）：可能是登记的环境不对。
pub fn is_bad_token(status: u16, reason: &str) -> bool {
    status == 410 || (status == 400 && reason == "BadDeviceToken")
}

/// 签给 APNs 的 JWT（ES256）：`header.claims` 交给 `sign` 签（P-256、SHA-256，签名是定长的 r‖s），再拼上
/// 签名。`iat` 是签的时刻，Unix 秒。
pub fn apns_jwt<E>(
    key_id: &str,
    team_id: &str,
    iat: u64,
    sign: impl FnOnce(&[u8]) -> Result<Vec<u8>, E>,
) -> Result<String, E> {
    use crate::remote::encode_base64url;
    let header = serde_json::json!({ "alg": "ES256", "kid": key_id });
    let claims = serde_json::json!({ "iss": team_id, "iat": iat });
    let input = format!(
        "{}.{}",
        encode_base64url(header.to_string().as_bytes()),
        encode_base64url(claims.to_string().as_bytes())
    );
    let signature = sign(input.as_bytes())?;
    Ok(format!("{input}.{}", encode_base64url(&signature)))
}

/// Apple 给的 .p8 密钥文件（PEM）里 `-----` 行之间的 base64（标准字母表，带填充）解出来的 DER；不是 PEM 时为空。
pub fn pem_der(pem: &str) -> Option<Vec<u8>> {
    let text: String = pem.lines().map(str::trim).filter(|line| !line.starts_with("-----")).collect();
    // 换成 base64url 的字母表、去掉填充，借 `decode_base64url` 解。
    let url: String = text
        .trim_end_matches('=')
        .chars()
        .map(|c| match c {
            '+' => '-',
            '/' => '_',
            c => c,
        })
        .collect();
    crate::remote::decode_base64url(&url).ok().filter(|der| !der.is_empty())
}

/// 通知是哪一种。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationKind {
    /// agent 在等回答。
    #[default]
    Blocked,
    /// 看板上的任务做完了：agent 干完活停下来，不是在等回答。`Notification` 的 `title` 是任务标题，
    /// `agent`、`lines` 为空。
    TodoDone,
    /// 看板上的任务没做成（agent 报了 `todo::Outcome::Failed`）。`title` 是任务标题，`lines` 是 agent 报的
    /// 结果开头几行，`agent` 为空。
    TodoFailed,
    /// agent 干完活停在空闲（不是看板任务的会话）。`title` 是会话标题，`agent` 是 agent 的名字，`lines` 为空。
    AgentDone,
}

impl NotificationKind {
    fn is_blocked(&self) -> bool {
        *self == Self::Blocked
    }
}

/// 一条通知里的东西。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notification {
    /// 手机注册时给这台电脑编的 UUID（`ClientMsg::PushRegister::machine`），原样带回，手机据此认出
    /// 是哪台电脑。
    pub machine: String,
    /// 电脑的名字，最多 `TEXT_LIMIT` 个字。
    pub machine_name: String,
    pub session: SessionId,
    /// 会话的标题，最多 `TEXT_LIMIT` 个字。
    pub title: String,
    /// agent 给人看的名字（「Claude Code」）；不知道时为空。
    pub agent: String,
    /// 屏幕底部的问题，最多 `BLOCKED_LINES` 行、每行 `LINE_LIMIT` 个字；不带屏幕文字时为空。
    pub lines: Vec<String>,
    /// 等回答时不写出来。
    #[serde(default, skip_serializing_if = "NotificationKind::is_blocked")]
    pub kind: NotificationKind,
}

impl Notification {
    /// 按会话的状态和屏幕底部的几行（宿主那边取好的）拼出来：标题是程序设置的标题，没有时
    /// 是前台程序名或目录名，都没有时是「终端」；标题、电脑名截到 `TEXT_LIMIT` 个字；`lines` 只留最后
    /// `BLOCKED_LINES` 行，每行截到 `LINE_LIMIT` 个字。不是 agent 在前台时 `agent` 为空。
    pub fn new(machine: String, machine_name: &str, session: SessionId, meta: &SessionMeta, lines: &[String]) -> Self {
        let title = [&meta.title, &meta.fallback_title]
            .into_iter()
            .flatten()
            .find(|title| !title.is_empty())
            .map_or(UNTITLED, String::as_str);
        let agent = meta.agent.map_or("", |agent| agent.kind.display_name());
        let lines = &lines[lines.len().saturating_sub(BLOCKED_LINES)..];
        Self {
            machine,
            machine_name: clipped(machine_name, TEXT_LIMIT),
            session,
            title: clipped(title, TEXT_LIMIT),
            agent: agent.to_owned(),
            lines: lines.iter().map(|line| clipped(line, LINE_LIMIT)).collect(),
            kind: NotificationKind::Blocked,
        }
    }

    /// 任务 `title` 做完了：它的会话是 `session`；标题、电脑名截到 `TEXT_LIMIT` 个字。
    pub fn todo_done(machine: String, machine_name: &str, session: SessionId, title: &str) -> Self {
        Self {
            machine,
            machine_name: clipped(machine_name, TEXT_LIMIT),
            session,
            title: clipped(title, TEXT_LIMIT),
            agent: String::new(),
            lines: Vec::new(),
            kind: NotificationKind::TodoDone,
        }
    }

    /// 任务 `title` 没做成：它的会话是 `session`，`lines` 是结果，只留前 `BLOCKED_LINES` 行。
    pub fn todo_failed(machine: String, machine_name: &str, session: SessionId, title: &str, lines: &[String]) -> Self {
        Self {
            lines: lines.iter().take(BLOCKED_LINES).map(|line| clipped(line, LINE_LIMIT)).collect(),
            kind: NotificationKind::TodoFailed,
            ..Self::todo_done(machine, machine_name, session, title)
        }
    }

    /// 会话 `session` 里的 agent 做完了：`title` 是会话标题，`agent` 是 agent 的名字，没有正文。
    pub fn agent_done(machine: String, machine_name: &str, session: SessionId, meta: &SessionMeta) -> Self {
        Self { kind: NotificationKind::AgentDone, ..Self::new(machine, machine_name, session, meta, &[]) }
    }

    /// 请求头 `apns-collapse-id`：会话标识，同一个会话的新通知替掉旧的。
    pub fn collapse_id(&self) -> String {
        self.session.to_string()
    }
}

/// 通知的 APNs payload：标题是「<agent> 在等你回答」（没有 agent 时是另一句，任务做完时是「任务做完了」，agent
/// 做完时是「<agent> 做完了」），
/// 副标题是标题和电脑名，
/// 文字在手机端的本地化表里；正文是屏幕上的几行，没有时不写；同一台电脑的归一组（`thread-id`）。
/// 超过 `MAX_APNS_PAYLOAD` 字节时先从最上面一行起删 `lines`，删完还超就把标题一次次缩短一半；标题
/// 删光了还超（电脑名没按 `Notification::new` 截过才会）时为 `None`。
pub fn notify_payload(notification: &Notification) -> Option<Vec<u8>> {
    fit(notification).map(|(bytes, _)| bytes)
}

/// 官方 App 为一台电脑向中转服务换句柄（`RELAY_REGISTER`）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayRegister {
    /// `RELAY_VERSION`。
    pub v: u32,
    /// APNs 的环境；FCM 时填 `Production`，中转不看。
    pub env: ApnsEnv,
    /// APNs 的 device token（十六进制），或者 FCM 的 registration token 原文。
    pub token: String,
    /// 手机给这台电脑编的 UUID（`ClientMsg::PushRegister::machine`）。
    pub machine: String,
    #[serde(default, skip_serializing_if = "PushService::is_apns")]
    pub service: PushService,
}

/// `RELAY_REGISTER` 的回话。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayHandle {
    /// 不透明，由 base64url 字母（`A-Z a-z 0-9 - _`）组成，最多 `MAX_TOKEN_LEN` 个。
    pub handle: String,
}

/// 经中转服务发通知（`RELAY_NOTIFY`）：发给 APNs 时中转服务照 `notify_payload` 拼 payload，请求头照直连时
/// 的写；发给 FCM 时照 `fcm_message` 拼。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayNotify {
    /// `RELAY_VERSION`。
    pub v: u32,
    /// 手机登记时交来的句柄（`RelayHandle`）。
    pub handle: String,
    /// 过了这个时刻就不送了：APNs 的 `apns-expiration`，FCM 的 `ttl` 也按它算。Unix 秒。
    pub expiration: u64,
    pub notification: Notification,
}

impl RelayNotify {
    /// 过期时刻是 `now` 加 `EXPIRES_AFTER`，内容照 `notify_payload` 删减到装得下；装不下时为 `None`。
    pub fn new(handle: String, notification: &Notification, now: u64) -> Option<Self> {
        let (_, notification) = fit(notification)?;
        Some(Self { v: RELAY_VERSION, handle, expiration: now + EXPIRES_AFTER, notification })
    }
}

/// 发给 FCM 的通知：FCM HTTP v1 `messages:send` 的请求体，发给 registration token `token`，`expiration`
/// 和 `now` 都是 Unix 秒，两者之差是 `ttl`（已经过了时是 0）。
///
/// 只带 `data`，值都是字符串：`kind` 是 `NotificationKind` 的写法（等回答的也写），`machine`、`machine_name`、
/// `session`、`title`、`agent` 照 `Notification`，`body` 是 `lines` 用换行连起来的。`android` 里是高优先级、
/// `collapse_key` 是会话标识，同一个会话的新通知替掉还没送到的旧的。`data` 超过 `MAX_FCM_DATA` 字节时
/// 照 `notify_payload` 的规矩删行、缩短标题，删光了还超时为 `None`。
pub fn fcm_message(token: &str, notification: &Notification, expiration: u64, now: u64) -> Option<Vec<u8>> {
    let (_, notification) =
        fit_within(notification, MAX_FCM_DATA, |notification| serde_json::to_vec(&FcmData::new(notification)).ok())?;
    let message = FcmMessage {
        token,
        data: FcmData::new(&notification),
        android: FcmAndroid {
            priority: "HIGH",
            ttl: format!("{}s", expiration.saturating_sub(now)),
            collapse_key: notification.collapse_id(),
        },
    };
    serde_json::to_vec(&FcmRequest { message }).ok()
}

/// FCM 的 registration token：1 到 `MAX_FCM_TOKEN_LEN` 个 `A-Z a-z 0-9 : _ -`。
pub fn is_fcm_token(token: &str) -> bool {
    let valid = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b':' | b'_' | b'-');
    (1..=MAX_FCM_TOKEN_LEN).contains(&token.len()) && token.bytes().all(valid)
}

/// Firebase 控制台下载的服务账号 JSON 里发 FCM 要用的几项，都不为空。
#[derive(Clone, PartialEq, Eq)]
pub struct FcmServiceAccount {
    pub client_email: String,
    /// PEM 包着的 PKCS#8 RSA 私钥。
    pub private_key: String,
    pub project_id: String,
    /// 换 access token 的端点，也是签给 Google 的 JWT 的 `aud`。
    pub token_uri: String,
}

impl FcmServiceAccount {
    /// 读服务账号 JSON 的原文。错误是接在文件名后面的半句（``has no `token_uri` ``）。私钥是不是 RSA
    /// 由调用方签名时自己核对。
    pub fn parse(text: &str) -> Result<Self, String> {
        let account: serde_json::Value =
            serde_json::from_str(text).map_err(|err| format!("is not a service account JSON: {err}"))?;
        let field = |name: &str| {
            account[name]
                .as_str()
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
                .ok_or_else(|| format!("has no `{name}`"))
        };
        Ok(Self {
            client_email: field("client_email")?,
            private_key: field("private_key")?,
            project_id: field("project_id")?,
            token_uri: field("token_uri")?,
        })
    }

    /// 这个 Firebase 项目发消息（`messages:send`）的网址。
    pub fn send_url(&self) -> String {
        format!("https://fcm.googleapis.com/v1/projects/{}/messages:send", self.project_id)
    }
}

/// 向 `token_uri` 换 access token 用的 JWT（RS256）：`header.claims` 交给 `sign` 签（RSASSA-PKCS1-v1_5、
/// SHA-256），再拼上签名。`iat` 是签的时刻，Unix 秒。
pub fn fcm_assertion<E>(
    client_email: &str,
    token_uri: &str,
    iat: u64,
    sign: impl FnOnce(&[u8]) -> Result<Vec<u8>, E>,
) -> Result<String, E> {
    use crate::remote::encode_base64url;
    let header = serde_json::json!({ "alg": "RS256", "typ": "JWT" });
    let claims = serde_json::json!({
        "iss": client_email,
        "scope": FCM_SCOPE,
        "aud": token_uri,
        "iat": iat,
        "exp": iat + JWT_LIFETIME,
    });
    let input = format!(
        "{}.{}",
        encode_base64url(header.to_string().as_bytes()),
        encode_base64url(claims.to_string().as_bytes())
    );
    let signature = sign(input.as_bytes())?;
    Ok(format!("{input}.{}", encode_base64url(&signature)))
}

/// 拿 `fcm_assertion` 签的 JWT 换 access token 的请求体（`application/x-www-form-urlencoded`，`POST` 到
/// `token_uri`）。JWT 只有 base64url 字母和点，不用再转义。
pub fn fcm_token_request(assertion: &str) -> String {
    format!("grant_type={GRANT_TYPE}&assertion={assertion}")
}

/// 从 token 端点的回话里读出 access token 和它还有几秒过期（`expires_in`）。读不到时 `Err` 是回话里的
/// `error`，有 `error_description` 时接在后面；连这些也没有时为空。
pub fn fcm_access_token(body: &[u8]) -> Result<(String, u64), String> {
    let body: serde_json::Value = serde_json::from_slice(body).unwrap_or_default();
    if let (Some(token), Some(lifetime)) = (body["access_token"].as_str(), body["expires_in"].as_u64()) {
        return Ok((token.to_owned(), lifetime));
    }
    let error = body["error"].as_str().unwrap_or_default();
    Err(match body["error_description"].as_str() {
        Some(description) if !description.is_empty() => format!("{error}: {description}"),
        _ => error.to_owned(),
    })
}

/// FCM 的回话（HTTP 状态和响应体）换成电脑认得的 APNs 状态和原因：成功是 200、原因为空；token 作废了
/// （`UNREGISTERED`）是 410 `Unregistered`，token 不对（针对 token 的 `INVALID_ARGUMENT`、
/// `SENDER_ID_MISMATCH`）是 400 `BadDeviceToken`，电脑见了都删掉登记；限额（`QUOTA_EXCEEDED`）是 429
/// `TooManyRequests`。别的照 FCM 的状态带回，原因是它的错误码。
pub fn fcm_apns_status(status: u16, body: &[u8]) -> (u16, String) {
    if (200..300).contains(&status) {
        return (200, String::new());
    }
    let body: serde_json::Value = serde_json::from_slice(body).unwrap_or_default();
    let error = &body["error"];
    let details = error["details"].as_array().map(Vec::as_slice).unwrap_or_default();
    let code = details_of(details, "google.firebase.fcm.v1.FcmError")
        .find_map(|detail| detail["errorCode"].as_str())
        .or_else(|| error["status"].as_str())
        .unwrap_or_default();
    let about_token = || {
        let field = details_of(details, "google.rpc.BadRequest")
            .flat_map(|detail| detail["fieldViolations"].as_array().map(Vec::as_slice).unwrap_or_default())
            .any(|violation| violation["field"] == "message.token");
        let message = error["message"].as_str().unwrap_or_default().to_ascii_lowercase();
        field || message.contains("registration token")
    };
    let (status, reason) = match code {
        "UNREGISTERED" => (410, "Unregistered"),
        "SENDER_ID_MISMATCH" => (400, "BadDeviceToken"),
        "INVALID_ARGUMENT" if about_token() => (400, "BadDeviceToken"),
        "QUOTA_EXCEEDED" => (429, "TooManyRequests"),
        code => (status, code),
    };
    (status, reason.to_owned())
}

/// FCM 错误详情里 `@type` 是 `type_name` 的那几项。
fn details_of<'a>(
    details: &'a [serde_json::Value],
    type_name: &'a str,
) -> impl Iterator<Item = &'a serde_json::Value> + 'a {
    details.iter().filter(move |detail| {
        detail["@type"].as_str().is_some_and(|t| t.strip_prefix("type.googleapis.com/") == Some(type_name))
    })
}

/// APNs 回错误时的响应体（`{"reason":"BadDeviceToken"}` 这类），中转服务出错时也回这个样子。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushError {
    pub reason: String,
}

/// APNs payload 外面那一层。
#[derive(Serialize)]
struct Payload<'a> {
    aps: Aps<'a>,
    machine: &'a str,
    session: SessionId,
}

/// payload 的 `aps`，键名按 APNs 的规定。
#[derive(Serialize)]
#[serde(rename_all = "kebab-case")]
struct Aps<'a> {
    alert: Alert<'a>,
    sound: &'static str,
    thread_id: &'a str,
}

#[derive(Serialize)]
#[serde(rename_all = "kebab-case")]
struct Alert<'a> {
    title_loc_key: &'static str,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    title_loc_args: Vec<&'a str>,
    subtitle_loc_key: &'static str,
    subtitle_loc_args: Vec<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    body: Option<String>,
}

fn encode(notification: &Notification) -> Option<Vec<u8>> {
    let (title_loc_key, title_loc_args) = match notification.kind {
        NotificationKind::TodoDone => (TODO_DONE_TITLE_KEY, Vec::new()),
        NotificationKind::TodoFailed => (TODO_FAILED_TITLE_KEY, Vec::new()),
        NotificationKind::AgentDone => (AGENT_DONE_TITLE_KEY, vec![notification.agent.as_str()]),
        NotificationKind::Blocked if notification.agent.is_empty() => (TITLE_KEY_UNNAMED, Vec::new()),
        NotificationKind::Blocked => (TITLE_KEY, vec![notification.agent.as_str()]),
    };
    let alert = Alert {
        title_loc_key,
        title_loc_args,
        subtitle_loc_key: SUBTITLE_KEY,
        subtitle_loc_args: vec![&notification.title, &notification.machine_name],
        body: (!notification.lines.is_empty()).then(|| notification.lines.join("\n")),
    };
    let aps = Aps { alert, sound: "default", thread_id: &notification.machine };
    // 只有结构体、字符串和数，编不出来的情况实际不会有。
    serde_json::to_vec(&Payload { aps, machine: &notification.machine, session: notification.session }).ok()
}

/// FCM 请求体外面那一层。
#[derive(Serialize)]
struct FcmRequest<'a> {
    message: FcmMessage<'a>,
}

#[derive(Serialize)]
struct FcmMessage<'a> {
    token: &'a str,
    data: FcmData<'a>,
    android: FcmAndroid,
}

/// FCM 消息的 `data`。
#[derive(Serialize)]
struct FcmData<'a> {
    kind: NotificationKind,
    machine: &'a str,
    machine_name: &'a str,
    session: SessionId,
    title: &'a str,
    agent: &'a str,
    body: String,
}

impl<'a> FcmData<'a> {
    fn new(notification: &'a Notification) -> Self {
        Self {
            kind: notification.kind,
            machine: &notification.machine,
            machine_name: &notification.machine_name,
            session: notification.session,
            title: &notification.title,
            agent: &notification.agent,
            body: notification.lines.join("\n"),
        }
    }
}

#[derive(Serialize)]
struct FcmAndroid {
    priority: &'static str,
    ttl: String,
    collapse_key: String,
}

/// 编出来超过 `MAX_APNS_PAYLOAD` 时照 `notify_payload` 说的删行、缩短标题。返回编好的 payload 和删减后
/// 的内容。
fn fit(notification: &Notification) -> Option<(Vec<u8>, Notification)> {
    fit_within(notification, MAX_APNS_PAYLOAD, encode)
}

/// `encode` 编出来超过 `limit` 字节时照 `notify_payload` 说的删行、缩短标题。
fn fit_within(
    notification: &Notification,
    limit: usize,
    encode: impl Fn(&Notification) -> Option<Vec<u8>>,
) -> Option<(Vec<u8>, Notification)> {
    let mut notification = notification.clone();
    loop {
        let bytes = encode(&notification)?;
        if bytes.len() <= limit {
            return Some((bytes, notification));
        }
        if !notification.lines.is_empty() {
            notification.lines.remove(0);
            continue;
        }
        let chars = notification.title.chars().count();
        if chars == 0 {
            return None;
        }
        notification.title = clipped(&notification.title, chars / 2);
    }
}

/// 超过 `limit` 个字（按 Unicode 标量数）时留前 `limit - 1` 个加「…」。
fn clipped(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(limit.saturating_sub(1)).collect();
    if limit > 0 {
        out.push('…');
    }
    out
}

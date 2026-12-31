use futures_util::{SinkExt, StreamExt};
use prost::Message as ProstMessage;
use reqwest::{Client as HttpClient, RequestBuilder, Url};
use base64::Engine as _;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::json;
use std::{collections::HashMap, convert::Infallible, sync::Arc, time::Duration};
use tokio::{
    net::TcpStream,
    sync::{Mutex, watch},
    time::{Instant, sleep, sleep_until, timeout},
};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async_with_config,
    tungstenite::{Message, protocol::WebSocketConfig},
};

const API: &str = "https://open.feishu.cn";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(12);
const WRITE_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_PAYLOAD: usize = 1024 * 1024;
/// 连接存活超过该时长才把重连计数清零。
const STABLE_CONNECTION: Duration = Duration::from_secs(30);

/// 重连退避：1s 起翻倍，上限 60s（1,2,4,8,16,32,60,60…）。
pub fn backoff(attempt: u32) -> Duration {
    Duration::from_secs((1_u64 << attempt.min(6)).min(60))
}

pub struct Config {
    pub app_id: String,
    pub app_secret: String,
}

/// 消息里的一个图片 / 视频 / 文件。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MediaRef {
    /// 资源所在的消息（下载接口要用）。
    pub message_id: String,
    pub key: String,
    pub kind: MediaKind,
    /// 对方的文件名，只用来提示，不用来存盘。
    pub name: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MediaKind {
    Image,
    Video,
    File,
}

/// 经接口读到的一条历史消息（只取找素材要用的字段）。
#[derive(Debug, Clone, PartialEq)]
pub struct SentMessage {
    pub message_id: String,
    pub sender_open_id: String,
    /// 是应用（机器人）发的。
    pub from_app: bool,
    pub create_time_ms: i64,
    pub thread_id: Option<String>,
    pub media: Vec<MediaRef>,
}

/// 用户点了卡片上的按钮。
#[derive(Debug, Clone, PartialEq)]
pub struct CardAction {
    pub operator_open_id: String,
    /// 按钮上带的值。
    pub value: serde_json::Value,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct IncomingMessage {
    pub message_id: String,
    pub chat_id: String,
    pub sender_open_id: String,
    /// 发送人的 union_id：同一企业内跨应用一致（open_id 按应用区分），判断「是不是机器人主人」只认它。
    pub sender_union_id: Option<String>,
    pub text: String,
    pub is_group: bool,
    pub mentions_bot: bool,
    /// 飞书消息类型：text / post / image / file / merge_forward 等。
    pub message_type: String,
    /// 被回复（引用）的消息 ID。
    pub parent_id: Option<String>,
    pub root_id: Option<String>,
    pub create_time_ms: i64,
    /// 消息里被 @ 的所有人的 union_id（含机器人自己，缺失或为空的跳过）。
    pub mention_union_ids: Vec<String>,
    /// 发送者是其他机器人（`sender_type` 为 bot / app）。机器人没开「接收其他机器人的消息」时由分发层丢掉。
    /// 要收到这类消息，飞书应用还需开通 `im:message.group_msg.include_bot:read`。
    pub from_bot: bool,
    /// 消息里的图片、视频、文件。
    #[serde(default)]
    pub media: Vec<MediaRef>,
    /// 所在话题；不在话题里为 None。
    #[serde(default)]
    pub thread_id: Option<String>,
}

impl IncomingMessage {
    /// 所在话题的第一条消息；不在话题里就是它自己（回复会把话题开在它上面）。
    pub fn topic_root(&self) -> &str {
        self.root_id.as_deref().filter(|_| self.thread_id.is_some()).unwrap_or(&self.message_id)
    }
}

pub enum Status {
    Connecting,
    Connected,
    Disconnected(String),
    AppDeleted,
}

pub const APP_DELETED: &str = "飞书应用已被删除";

#[derive(Clone)]
pub struct Client {
    config: Arc<Config>,
    api: String,
    http: Result<HttpClient, &'static str>,
    token: Arc<Mutex<Option<Token>>>,
    /// 用话题形式回复的消息（群消息），最近 `TOPIC_CAP` 条。
    topics: Arc<std::sync::Mutex<std::collections::VecDeque<String>>>,
}

const TOPIC_CAP: usize = 1000;

struct Token {
    value: String,
    refresh_at: Instant,
}

#[derive(Deserialize)]
struct ApiResponse {
    code: i64,
}

#[derive(Deserialize)]
struct ReplyResponse {
    code: i64,
    data: Option<ReplyData>,
}

#[derive(Deserialize)]
struct ReplyData {
    message_id: String,
}

#[derive(Deserialize)]
struct ReactionResponse {
    code: i64,
    data: Option<ReactionData>,
}

#[derive(Deserialize)]
struct ReactionData {
    reaction_id: String,
}

/// 按扩展名映射到飞书 `im/v1/files` 接受的 `file_type`。
pub(crate) fn feishu_file_type(file_name: &str) -> &'static str {
    let ext = std::path::Path::new(file_name)
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase());
    match ext.as_deref() {
        Some("xls" | "xlsx") => "xls",
        Some("doc" | "docx") => "doc",
        Some("ppt" | "pptx") => "ppt",
        Some("pdf") => "pdf",
        Some("mp4") => "mp4",
        Some("opus") => "opus",
        _ => "stream",
    }
}

/// 构造 `POST /open-apis/im/v1/files` 的 `multipart/form-data` 请求体（零额外依赖）。
pub(crate) fn build_multipart_file(boundary: &str, file_type: &str, file_name: &str, bytes: &[u8]) -> Vec<u8> {
    let safe_name = file_name.replace(['\r', '\n', '"'], "_");
    let mut out = Vec::with_capacity(bytes.len() + 512);
    out.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    out.extend_from_slice(b"Content-Disposition: form-data; name=\"file_type\"\r\n\r\n");
    out.extend_from_slice(file_type.as_bytes());
    out.extend_from_slice(b"\r\n");

    out.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    out.extend_from_slice(b"Content-Disposition: form-data; name=\"file_name\"\r\n\r\n");
    out.extend_from_slice(safe_name.as_bytes());
    out.extend_from_slice(b"\r\n");

    out.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    out.extend_from_slice(
        format!("Content-Disposition: form-data; name=\"file\"; filename=\"{safe_name}\"\r\n").as_bytes(),
    );
    out.extend_from_slice(b"Content-Type: application/octet-stream\r\n\r\n");
    out.extend_from_slice(bytes);
    out.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    out
}

/// 上传超时：60 秒起，每 10MB 再加 60 秒（向上取整）。大视频走慢网络也能传完。
pub(crate) fn upload_timeout(len: usize) -> Duration {
    const STEP: usize = 10 * 1024 * 1024;
    Duration::from_secs(60 + 60 * len.div_ceil(STEP) as u64)
}

/// `im/v1/images` 的表单：`image_type=message` + 图片内容。
pub(crate) fn build_multipart_image(boundary: &str, file_name: &str, bytes: &[u8]) -> Vec<u8> {
    let safe_name = file_name.replace(['\r', '\n', '"'], "_");
    let mut out = Vec::with_capacity(bytes.len() + 256);
    out.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    out.extend_from_slice(b"Content-Disposition: form-data; name=\"image_type\"\r\n\r\nmessage\r\n");
    out.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    out.extend_from_slice(format!("Content-Disposition: form-data; name=\"image\"; filename=\"{safe_name}\"\r\n").as_bytes());
    out.extend_from_slice(b"Content-Type: application/octet-stream\r\n\r\n");
    out.extend_from_slice(bytes);
    out.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    out
}

#[derive(Deserialize)]
struct UploadResponse {
    code: i64,
    #[serde(default)]
    msg: String,
    data: Option<serde_json::Value>,
}

fn valid_message_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

#[derive(Deserialize)]
struct TokenResponse {
    code: i64,
    tenant_access_token: Option<String>,
    expire: Option<u64>,
}

#[derive(Deserialize)]
struct BotResponse {
    code: i64,
    bot: Option<Bot>,
}

#[derive(Deserialize)]
struct Bot {
    open_id: String,
    app_name: Option<String>,
}

#[derive(Deserialize)]
struct EndpointResponse {
    code: i64,
    data: Option<Endpoint>,
}

#[derive(Deserialize)]
struct Endpoint {
    #[serde(rename = "URL")]
    url: String,
    #[serde(rename = "ClientConfig")]
    config: Option<SocketConfig>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct SocketConfig {
    ping_interval: Option<u64>,
    reconnect_interval: Option<u64>,
}

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

impl Client {
    pub fn new(config: Config) -> Self {
        Self::with_base_url(config, API)
    }

    /// 指定 HTTP 接口根地址（测试用 mock 服务器；生产用 `new`）。
    pub fn with_base_url(config: Config, api: &str) -> Self {
        let http = HttpClient::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(REQUEST_TIMEOUT)
            .build()
            .map_err(|_| "无法初始化飞书 HTTPS 客户端");
        Self {
            config: Arc::new(config),
            api: api.trim_end_matches('/').to_owned(),
            http,
            token: Arc::new(Mutex::new(None)),
            topics: Arc::default(),
        }
    }

    /// 之后对这条消息的所有回复（文字、卡片、文件、视频）都收进它的话题；发不进去时自动改为普通回复。
    pub fn use_topic(&self, message_id: &str) {
        let mut topics = self.topics.lock().unwrap_or_else(|e| e.into_inner());
        if topics.iter().any(|m| m == message_id) {
            return;
        }
        if topics.len() >= TOPIC_CAP {
            topics.pop_front();
        }
        topics.push_back(message_id.to_string());
    }

    fn http(&self) -> Result<&HttpClient, String> {
        self.http.as_ref().map_err(|error| error.to_string())
    }

    pub async fn probe(&self) -> Result<(), String> {
        self.bot_open_id().await?;
        self.endpoint().await?;
        Ok(())
    }

    async fn tenant_token(&self) -> Result<String, String> {
        let api = &self.api;
        let mut cache = self.token.lock().await;
        if let Some(token) = cache
            .as_ref()
            .filter(|token| Instant::now() < token.refresh_at)
        {
            return Ok(token.value.clone());
        }
        let response: TokenResponse = request_json(
            self.http()?
                .post(format!(
                    "{api}/open-apis/auth/v3/tenant_access_token/internal"
                ))
                .json(&json!({
                    "app_id": self.config.app_id,
                    "app_secret": self.config.app_secret,
                })),
            "获取飞书访问令牌",
        )
        .await?;
        check_code(response.code, "获取飞书访问令牌")?;
        let value = response
            .tenant_access_token
            .filter(|token| !token.is_empty())
            .ok_or_else(|| "飞书访问令牌响应不完整".to_owned())?;
        let ttl = response
            .expire
            .unwrap_or_default()
            .saturating_sub(60)
            .min(7200);
        *cache = Some(Token {
            value: value.clone(),
            refresh_at: Instant::now() + Duration::from_secs(ttl),
        });
        Ok(value)
    }

    pub async fn bot_name(&self) -> Option<String> {
        let name = self.bot_info().await.ok()?.app_name?;
        let name = name.trim();
        if name.is_empty() || name.chars().any(char::is_control) { return None; }
        let mut end = name.len().min(120);
        while !name.is_char_boundary(end) { end -= 1; }
        Some(name[..end].to_owned())
    }

    async fn bot_info(&self) -> Result<Bot, String> {
        let api = &self.api;
        let token = self.tenant_token().await?;
        let response: BotResponse = request_json(
            self.http()?
                .get(format!("{api}/open-apis/bot/v3/info"))
                .bearer_auth(token),
            "获取飞书机器人信息",
        )
        .await?;
        check_code(response.code, "获取飞书机器人信息")?;
        response.bot.filter(|bot| !bot.open_id.is_empty()).ok_or_else(|| {
            "无法获取飞书机器人信息，请在飞书应用里开启机器人能力".to_owned()
        })
    }

    async fn bot_open_id(&self) -> Result<String, String> {
        Ok(self.bot_info().await?.open_id)
    }

    async fn endpoint(&self) -> Result<(Url, i32, SocketConfig), String> {
        let api = &self.api;
        let response: EndpointResponse = request_json(
            self.http()?
                .post(format!("{api}/callback/ws/endpoint"))
                .header("locale", "zh")
                .json(&json!({
                    "AppID": self.config.app_id,
                    "AppSecret": self.config.app_secret,
                })),
            "获取飞书长连接地址",
        )
        .await?;
        check_code(response.code, "获取飞书长连接地址")?;
        let endpoint = response
            .data
            .ok_or_else(|| "飞书没有返回长连接地址".to_owned())?;
        let (url, service) = validate_endpoint(&endpoint.url)?;
        Ok((url, service, endpoint.config.unwrap_or_default()))
    }

    /// 回复一条消息，返回新消息的 message_id（供续聊映射用）。
    pub async fn reply(&self, message_id: &str, text: &str) -> Result<Option<String>, String> {
        self.reply_content(message_id, "text", json!({ "text": text }))
            .await
    }

    /// 同 `reply`，但以话题形式回复。
    pub async fn reply_in_thread(&self, message_id: &str, text: &str) -> Result<Option<String>, String> {
        self.reply_message(message_id, "text", json!({ "text": text }), true).await
    }

    /// 用消息卡片回复（`msg_type: interactive`，content 是卡片 JSON 的字符串），返回新消息的 message_id。
    /// 卡片内容由调用方生成（见 `review_card::render` 或通用 Markdown 卡片）。
    pub async fn reply_card(&self, message_id: &str, card: &serde_json::Value) -> Result<Option<String>, String> {
        self.reply_content(message_id, "interactive", card.clone())
            .await
    }

    /// 同 `reply_card`，但以话题形式回复：原消息还没有话题就开一个，已有就接在里面。
    pub async fn reply_card_in_thread(&self, message_id: &str, card: &serde_json::Value) -> Result<Option<String>, String> {
        self.reply_message(message_id, "interactive", card.clone(), true).await
    }

    /// 上传文件到飞书并返回 `file_key`（需应用开启 `im:resource` 权限）。
    pub async fn upload_file(&self, file_name: &str, bytes: &[u8]) -> Result<String, String> {
        if file_name.trim().is_empty() {
            return Err("文件名不能为空".into());
        }
        if bytes.is_empty() {
            return Err("文件内容为空".into());
        }
        let boundary = format!("----BeetleBoundary{}", uuid::Uuid::new_v4().simple());
        let payload = bytes::Bytes::from(build_multipart_file(&boundary, feishu_file_type(file_name), file_name, bytes));
        self.post_upload("files", &boundary, payload, "上传飞书文件", "file_key").await
    }

    /// 上传图片（消息用）并返回 `image_key`（需 `im:resource`）。视频消息的封面用它。
    pub async fn upload_image(&self, file_name: &str, bytes: &[u8]) -> Result<String, String> {
        if bytes.is_empty() {
            return Err("图片内容为空".into());
        }
        let boundary = format!("----BeetleBoundary{}", uuid::Uuid::new_v4().simple());
        let payload = bytes::Bytes::from(build_multipart_image(&boundary, file_name, bytes));
        self.post_upload("images", &boundary, payload, "上传飞书图片", "image_key").await
    }

    /// POST `im/v1/<kind>` 表单上传，取 `data.<key_field>`；令牌失效换新令牌重试一次。飞书拒绝时带上飞书的原因。
    async fn post_upload(&self, kind: &str, boundary: &str, payload: bytes::Bytes, what: &str, key_field: &str) -> Result<String, String> {
        let url = format!("{}/open-apis/im/v1/{kind}", self.api);
        let content_type = format!("multipart/form-data; boundary={boundary}");
        let timeout = upload_timeout(payload.len());
        let send = |token: String, body: bytes::Bytes| {
            Ok::<_, String>(
                self.http()?
                    .post(&url)
                    .timeout(timeout)
                    .bearer_auth(token)
                    .header(reqwest::header::CONTENT_TYPE, &content_type)
                    .body(body),
            )
        };
        let token = self.tenant_token().await?;
        let mut response: UploadResponse = request_json(send(token.clone(), payload.clone())?, what).await?;
        if matches!(response.code, 99991663 | 99991664 | 99991668) {
            let mut cache = self.token.lock().await;
            if cache.as_ref().is_some_and(|cached| cached.value == token) {
                *cache = None;
            }
            drop(cache);
            let fresh = self.tenant_token().await?;
            response = request_json(send(fresh, payload)?, what).await?;
        }
        if response.code != 0 && !response.msg.is_empty() {
            return Err(format!("{what}失败：{}（{}）", response.msg, response.code));
        }
        check_code(response.code, what)?;
        response
            .data
            .and_then(|d| d.get(key_field).and_then(|v| v.as_str()).map(String::from))
            .filter(|k| !k.is_empty())
            .ok_or_else(|| format!("飞书未返回 {key_field}"))
    }

    /// 上传 mp4 并用视频消息回复（`msg_type: media`，群里可直接播放）；有封面一并上传。返回新消息的 message_id。
    /// 只上传一次：视频消息发不出去时用同一个 file_key 改发文件消息；上传本身失败直接返回错误（重传结果也一样）。
    pub async fn reply_video(&self, message_id: &str, file_name: &str, bytes: &[u8], cover: Option<(&str, &[u8])>) -> Result<Option<String>, String> {
        if !valid_message_id(message_id) {
            return Err("消息 ID 不合法".into());
        }
        let file_key = self.upload_file(file_name, bytes).await?;
        let mut content = json!({ "file_key": file_key });
        if let Some((name, img)) = cover {
            match self.upload_image(name, img).await {
                Ok(key) => content["image_key"] = json!(key),
                Err(e) => eprintln!("视频封面上传失败（不带封面发送）：{e}"),
            }
        }
        match self.reply_content(message_id, "media", content).await {
            Ok(id) => Ok(id),
            Err(e) => {
                eprintln!("视频消息发送失败，改发文件消息：{e}");
                self.reply_content(message_id, "file", json!({ "file_key": file_key })).await
            }
        }
    }

    /// 上传并用文件消息回复（`msg_type: file`），返回新消息的 message_id。
    pub async fn reply_file(&self, message_id: &str, file_name: &str, bytes: &[u8]) -> Result<Option<String>, String> {
        if !valid_message_id(message_id) {
            return Err("消息 ID 不合法".into());
        }
        let file_key = self.upload_file(file_name, bytes).await?;
        self.reply_content(message_id, "file", json!({ "file_key": file_key }))
            .await
    }

    pub async fn working_reaction(&self, message_id: &str) -> Option<String> {
        let api = &self.api;
        if !valid_message_id(message_id) {
            return None;
        }
        let url = format!("{api}/open-apis/im/v1/messages/{message_id}/reactions");
        let response: ReactionResponse = request_json(
            self.http()
                .ok()?
                .post(url)
                .timeout(Duration::from_secs(3))
                .bearer_auth(self.tenant_token().await.ok()?)
                .json(&json!({ "reaction_type": { "emoji_type": "Typing" } })),
            "添加飞书处理中表情",
        )
        .await
        .ok()?;
        if response.code != 0 {
            eprintln!(
                "beetle: Feishu working reaction rejected (code {})",
                response.code
            );
            return None;
        }
        response.data.map(|data| data.reaction_id)
    }

    pub async fn remove_working_reaction(&self, message_id: &str, reaction_id: &str) {
        let api = &self.api;
        if !valid_message_id(message_id) || reaction_id.is_empty() || reaction_id.len() > 512 {
            return;
        }
        if let (Ok(http), Ok(token)) = (self.http(), self.tenant_token().await) {
            let Ok(mut url) = Url::parse(&format!(
                "{api}/open-apis/im/v1/messages/{message_id}/reactions"
            )) else {
                return;
            };
            if let Ok(mut segments) = url.path_segments_mut() {
                segments.push(reaction_id);
            }
            let _ = http
                .delete(url)
                .timeout(Duration::from_secs(3))
                .bearer_auth(token)
                .send()
                .await;
        }
    }

    async fn reply_content(
        &self,
        message_id: &str,
        kind: &str,
        content: serde_json::Value,
    ) -> Result<Option<String>, String> {
        let in_topic = self.topics.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|m| m == message_id);
        if in_topic {
            match self.reply_message(message_id, kind, content.clone(), true).await {
                // 只有飞书明确拒绝才换普通回复重发；超时之类说不清发没发出去的不重发，免得发两遍
                Err(e) if e.contains(REJECTED) => {}
                sent => return sent,
            }
        }
        self.reply_message(message_id, kind, content, false).await
    }

    async fn reply_message(&self, message_id: &str, kind: &str, content: serde_json::Value, in_thread: bool) -> Result<Option<String>, String> {
        if !valid_message_id(message_id) {
            return Err("消息 ID 不合法".into());
        }
        let mut body = json!({
            "msg_type": kind,
            "content": content.to_string(),
        });
        if in_thread {
            body["reply_in_thread"] = true.into();
        }
        let api = &self.api;
        let url = format!("{api}/open-apis/im/v1/messages/{message_id}/reply");
        self.send_content(&url, body).await
    }

    /// 往群里发一条新消息（不是回复），返回新消息的 message_id。`content` 是对应 `msg_type` 的内容 JSON。
    pub async fn send_to_chat(&self, chat_id: &str, kind: &str, content: serde_json::Value) -> Result<Option<String>, String> {
        if !valid_message_id(chat_id) {
            return Err("群 ID 不合法".into());
        }
        let body = json!({ "receive_id": chat_id, "msg_type": kind, "content": content.to_string() });
        let api = &self.api;
        self.send_content(&format!("{api}/open-apis/im/v1/messages?receive_id_type=chat_id"), body).await
    }

    /// 按邮箱查用户 ID（`id_type` 为 union_id / open_id，open_id 是本应用下的）；查不到（不在应用可用范围、邮箱不对）返回 None。
    /// 需要应用开通 `contact:user.id:readonly`（否则 99991672）。
    pub async fn user_id_by_email(&self, email: &str, id_type: &str) -> Result<Option<String>, String> {
        #[derive(Deserialize)]
        struct Resp {
            code: i64,
            #[serde(default)]
            msg: String,
            data: Option<Data>,
        }
        #[derive(Deserialize)]
        struct Data {
            #[serde(default)]
            user_list: Vec<Item>,
        }
        #[derive(Deserialize)]
        struct Item {
            #[serde(default)]
            user_id: Option<String>,
        }
        let email = email.trim();
        if email.is_empty() || !email.contains('@') {
            return Err("这个人在通讯录里没有邮箱，没法加进白名单".into());
        }
        let url = Url::parse_with_params(&format!("{}/open-apis/contact/v3/users/batch_get_id", self.api), &[("user_id_type", id_type)])
            .map_err(|e| format!("查用户 ID 的地址不合法：{e}"))?;
        let token = self.tenant_token().await?;
        let req = self.http()?.post(url).bearer_auth(token).json(&serde_json::json!({ "emails": [email] }));
        let resp: Resp = request_json(req, "查用户 ID").await.map_err(|e| {
            if e.contains("99991672") {
                format!("{e}；机器人应用要开通「通过手机号或邮箱获取用户 ID」权限（contact:user.id:readonly）并发布版本")
            } else {
                e
            }
        })?;
        if resp.code == 99991672 {
            return Err("机器人应用缺少「通过手机号或邮箱获取用户 ID」权限（contact:user.id:readonly），开通并发布版本后再试".into());
        }
        if resp.code != 0 {
            return Err(format!("查用户 ID 失败（飞书错误码 {}）{}", resp.code, resp.msg));
        }
        Ok(resp.data.and_then(|d| d.user_list.into_iter().find_map(|i| i.user_id.filter(|s| !s.is_empty()))))
    }

    /// 群成员（open_id, 名字），翻页取全。需要应用开通 `im:chat.members:read` / `im:chat:readonly` 之一（否则 99991672）。
    pub async fn chat_members(&self, chat_id: &str) -> Result<Vec<(String, String)>, String> {
        if !valid_message_id(chat_id) {
            return Err("群 ID 不合法".into());
        }
        #[derive(Deserialize)]
        struct Resp {
            code: i64,
            data: Option<Data>,
        }
        #[derive(Deserialize)]
        struct Data {
            #[serde(default)]
            items: Vec<Item>,
            #[serde(default)]
            has_more: bool,
            #[serde(default)]
            page_token: Option<String>,
        }
        #[derive(Deserialize)]
        struct Item {
            member_id: String,
            #[serde(default)]
            name: String,
        }
        let api = &self.api;
        let mut out = Vec::new();
        let mut page: Option<String> = None;
        for _ in 0..20 {
            let token = self.tenant_token().await?;
            let mut params = vec![("member_id_type", "open_id"), ("page_size", "100")];
            if let Some(p) = &page {
                params.push(("page_token", p.as_str()));
            }
            let url = Url::parse_with_params(&format!("{api}/open-apis/im/v1/chats/{chat_id}/members"), &params)
                .map_err(|e| format!("读取群成员的地址不合法：{e}"))?;
            let req = self.http()?.get(url).bearer_auth(token);
            let resp: Resp = request_json(req, "读取群成员").await?;
            check_code(resp.code, "读取群成员")?;
            let Some(data) = resp.data else { break };
            out.extend(data.items.into_iter().map(|i| (i.member_id, i.name)));
            match data.page_token.filter(|p| data.has_more && !p.is_empty()) {
                Some(p) => page = Some(p),
                None => break,
            }
        }
        Ok(out)
    }

    async fn read_messages(&self, url: Url) -> Result<Vec<SentMessage>, String> {
        let token = self.tenant_token().await?;
        let resp: UploadResponse = request_json(self.http()?.get(url).bearer_auth(token), "读取消息").await?;
        if resp.code != 0 {
            return Err(format!("读取消息失败：{}（{}）", resp.msg, resp.code));
        }
        let items = resp.data.as_ref().and_then(|d| d.get("items")).and_then(|i| i.as_array()).cloned().unwrap_or_default();
        Ok(items.iter().filter_map(sent_message).collect())
    }

    /// 读一条消息（需要 `im:message` 或 `im:message:readonly`）；已撤回返回 None。
    pub async fn message(&self, message_id: &str) -> Result<Option<SentMessage>, String> {
        if !valid_message_id(message_id) {
            return Err("消息 ID 不合法".into());
        }
        let url = Url::parse(&format!("{}/open-apis/im/v1/messages/{message_id}", self.api)).map_err(|e| e.to_string())?;
        // 合并转发会连里面的消息一起返回，只要本身那条
        Ok(self.read_messages(url).await?.into_iter().find(|m| m.message_id == message_id))
    }

    /// 读群（或话题）里一段时间的消息，最近的 50 条（群里需要 `im:message.group_msg`）。
    pub async fn recent_messages(&self, thread_id: Option<&str>, chat_id: &str, from_ms: i64, to_ms: i64) -> Result<Vec<SentMessage>, String> {
        // 接口的时间单位是秒，两头各放宽 1 秒；话题不支持按时间过滤，由调用方再筛
        let (start, end) = ((from_ms / 1000).to_string(), (to_ms / 1000 + 1).to_string());
        let mut q = vec![("sort_type", "ByCreateTimeDesc"), ("page_size", "50")];
        match thread_id {
            Some(t) => q.extend([("container_id_type", "thread"), ("container_id", t)]),
            None => q.extend([("container_id_type", "chat"), ("container_id", chat_id), ("start_time", &start), ("end_time", &end)]),
        }
        let url = Url::parse_with_params(&format!("{}/open-apis/im/v1/messages", self.api), &q).map_err(|e| e.to_string())?;
        self.read_messages(url).await
    }

    /// 下载消息里的图片 / 视频 / 文件到 `dest`，边下边写、超过 `max` 就停，返回字节数。错误文字可以直接接在文件名后面给用户看。
    pub async fn download(&self, m: &MediaRef, dest: &std::path::Path, max: u64) -> Result<u64, String> {
        use tokio::io::AsyncWriteExt;
        let too_big = || format!("超过 {} MB", max / 1024 / 1024);
        if !valid_message_id(&m.message_id) {
            return Err("所在的消息读不到".into());
        }
        let mut url = Url::parse(&format!("{}/open-apis/im/v1/messages/{}/resources", self.api, m.message_id)).map_err(|e| e.to_string())?;
        url.path_segments_mut().map_err(|_| "下载地址不合法")?.push(&m.key);
        url.query_pairs_mut().append_pair("type", if m.kind == MediaKind::Image { "image" } else { "file" });
        let token = self.tenant_token().await?;
        let mut resp = self
            .http()?
            .get(url)
            .timeout(upload_timeout(max as usize))
            .bearer_auth(token)
            .send()
            .await
            .map_err(|_| "下载失败（网络问题）".to_string())?;
        if !resp.status().is_success() {
            let body = resp.text().await.unwrap_or_default();
            // 234037：飞书自己的上限，超过 100MB 的资源不让下载
            return Err(if body.contains("234037") { too_big() } else { format!("下载失败{}", feishu_error_detail(&body).unwrap_or_default()) });
        }
        if resp.content_length().is_some_and(|n| n > max) {
            return Err(too_big());
        }
        let io = |e: std::io::Error| format!("保存失败（{e}）");
        let mut file = tokio::fs::File::create(dest).await.map_err(io)?;
        let mut n = 0u64;
        while let Some(chunk) = resp.chunk().await.map_err(|_| "下载中断".to_string())? {
            n += chunk.len() as u64;
            if n > max {
                return Err(too_big());
            }
            file.write_all(&chunk).await.map_err(io)?;
        }
        file.flush().await.map_err(io)?;
        if n == 0 { Err("是空文件".into()) } else { Ok(n) }
    }

    async fn send_content(
        &self,
        url: &str,
        body: serde_json::Value,
    ) -> Result<Option<String>, String> {
        let token = self.tenant_token().await?;
        let mut response: ReplyResponse = request_json(
            self.http()?.post(url).bearer_auth(&token).json(&body),
            "回复飞书消息",
        )
        .await?;

        // Retry only an explicit token rejection to avoid posting duplicate replies.
        if matches!(response.code, 99991663 | 99991664 | 99991668) {
            let mut cache = self.token.lock().await;
            if cache.as_ref().is_some_and(|cached| cached.value == token) {
                *cache = None;
            }
            drop(cache);
            let fresh = self.tenant_token().await?;
            response = request_json(
                self.http()?.post(url).bearer_auth(fresh).json(&body),
                "回复飞书消息",
            )
            .await?;
        }

        check_code(response.code, "回复飞书消息")?;
        Ok(response.data.map(|data| data.message_id))
    }

    pub async fn run(
        &self,
        mut stop: watch::Receiver<bool>,
        on_message: impl Fn(IncomingMessage) -> bool,
        on_card: impl Fn(CardAction) -> Option<serde_json::Value>,
        on_status: impl Fn(Status),
    ) {
        let reconnect = async {
            let mut attempt = 0_u32;
            loop {
                on_status(Status::Connecting);
                let result = self.open_socket().await;
                let (error, floor) = match result {
                    Ok((mut socket, service, config, bot_open_id)) => {
                        let connected_at = Instant::now();
                        on_status(Status::Connected);
                        // 服务端下发的重连间隔只作下限，退避仍按 backoff 走。
                        let floor = Duration::from_secs(config.reconnect_interval.unwrap_or(0).min(60));
                        let Err(error) = listen(
                            &mut socket,
                            service,
                            config,
                            &bot_open_id,
                            &self.config.app_id,
                            &on_message,
                            &on_card,
                        )
                        .await;
                        // 连接稳定存活够久才算恢复；接受后立即断开的不清零。
                        if connected_at.elapsed() >= STABLE_CONNECTION {
                            attempt = 0;
                        }
                        (error.to_owned(), floor)
                    }
                    Err(error) => (error, Duration::ZERO),
                };
                if error == APP_DELETED {
                    on_status(Status::AppDeleted);
                    break;
                }
                let delay = backoff(attempt).max(floor);
                attempt = attempt.saturating_add(1);
                on_status(Status::Disconnected(error));
                sleep(delay).await;
            }
        };
        tokio::select! {
            biased;
            _ = stop.wait_for(|stopped| *stopped) => {}
            _ = reconnect => {}
        }
    }

    async fn open_socket(&self) -> Result<(Socket, i32, SocketConfig, String), String> {
        let bot = self.bot_open_id().await?;
        let (url, service, config) = self.endpoint().await?;
        let websocket_config = WebSocketConfig::default()
            .max_message_size(Some(MAX_PAYLOAD))
            .max_frame_size(Some(MAX_PAYLOAD));
        let (socket, _) = timeout(
            REQUEST_TIMEOUT,
            connect_async_with_config(url.as_str(), Some(websocket_config), false),
        )
        .await
        .map_err(|_| "飞书长连接握手超时")?
        .map_err(|error| match error {
            tokio_tungstenite::tungstenite::Error::Http(response) => {
                format!(
                    "飞书长连接握手失败（HTTP {}）",
                    response.status().as_u16()
                )
            }
            _ => "飞书长连接握手失败".to_owned(),
        })?;
        Ok((socket, service, config, bot))
    }
}

async fn request_json<T: DeserializeOwned>(
    request: RequestBuilder,
    operation: &str,
) -> Result<T, String> {
    let response = request.send().await.map_err(|error| {
        let reason = if error.is_timeout() {
            "超时"
        } else {
            "请求失败"
        };
        format!("{operation}{reason}")
    })?;
    if !response.status().is_success() {
        let status = response.status().as_u16();
        // 飞书的 4xx 响应体里有 {code, msg}（如 99991672 缺权限并列出要开的权限），带出来才知道怎么处理
        let detail = response.text().await.ok().and_then(|t| feishu_error_detail(&t)).unwrap_or_default();
        return Err(format!("{operation}失败（HTTP {status}）{detail}"));
    }
    response
        .json()
        .await
        .map_err(|_| format!("{operation}返回内容无法解析"))
}

/// 飞书错误响应体 `{code, msg}` → 「：飞书错误码 N，原因」；缺权限（99991672）时点明是应用没开权限。不是这种格式返回 None。
fn feishu_error_detail(body: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(body).ok()?;
    let code = v.get("code")?.as_i64()?;
    let msg: String = v.get("msg").and_then(|m| m.as_str()).unwrap_or_default().chars().take(200).collect();
    let hint = if code == 99991672 { "（飞书应用缺少权限，按提示开通后发布版本）" } else { "" };
    Some(format!("：飞书错误码 {code}{hint}，{msg}"))
}

/// 飞书返回了错误码（请求没有生效）时，报错里都有这几个字。
const REJECTED: &str = "飞书错误码";

fn check_code(code: i64, operation: &str) -> Result<(), String> {
    match code {
        0 => Ok(()),
        10217 => Err(APP_DELETED.into()),
        _ => Err(format!("{operation}失败（{REJECTED} {code}）")),
    }
}

fn validate_endpoint(raw: &str) -> Result<(Url, i32), String> {
    let invalid = || "飞书返回了不可信的长连接地址".to_owned();
    let url = Url::parse(raw).map_err(|_| invalid())?;
    if url.scheme() != "wss"
        || !url
            .host_str()
            .is_some_and(|host| host.ends_with(".feishu.cn"))
        || url.port().is_some_and(|port| port != 443)
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(invalid());
    }
    let service = url
        .query_pairs()
        .find(|(key, _)| key == "service_id")
        .and_then(|(_, value)| value.parse::<i32>().ok())
        .filter(|service| *service > 0)
        .ok_or_else(invalid)?;
    Ok((url, service))
}

// Feishu's pbbp2 frame uses proto2 required fields, including zero-valued ping fields.
#[derive(Clone, PartialEq, ProstMessage)]
struct Frame {
    #[prost(uint64, required, tag = "1")]
    seq_id: u64,
    #[prost(uint64, required, tag = "2")]
    log_id: u64,
    #[prost(int32, required, tag = "3")]
    service: i32,
    #[prost(int32, required, tag = "4")]
    method: i32,
    #[prost(message, repeated, tag = "5")]
    headers: Vec<FrameHeader>,
    #[prost(string, optional, tag = "6")]
    payload_encoding: Option<String>,
    #[prost(string, optional, tag = "7")]
    payload_type: Option<String>,
    #[prost(bytes, optional, tag = "8")]
    payload: Option<Vec<u8>>,
    #[prost(string, optional, tag = "9")]
    log_id_new: Option<String>,
}

#[derive(Clone, PartialEq, ProstMessage)]
struct FrameHeader {
    #[prost(string, required, tag = "1")]
    key: String,
    #[prost(string, required, tag = "2")]
    value: String,
}

impl Frame {
    fn header(&self, key: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|header| header.key == key)
            .map(|header| header.value.as_str())
    }

    fn ping(service: i32) -> Self {
        let mut frame = Self {
            service,
            ..Self::default()
        };
        frame.headers.push(FrameHeader {
            key: "type".into(),
            value: "ping".into(),
        });
        frame
    }

    /// `reply` 是要交给飞书的应答内容（卡片点击用），按官方 SDK 的做法把 JSON 做 base64 放进 `data`。
    fn acknowledge(&mut self, code: u16, started: Instant, reply: Option<serde_json::Value>) {
        let data = reply.map(|v| base64::engine::general_purpose::STANDARD.encode(v.to_string()));
        self.headers.push(FrameHeader {
            key: "biz_rt".into(),
            value: started.elapsed().as_millis().to_string(),
        });
        self.payload = Some(
            json!({ "code": code, "headers": null, "data": data })
                .to_string()
                .into_bytes(),
        );
    }
}

async fn send(socket: &mut Socket, message: Message) -> Result<(), &'static str> {
    timeout(WRITE_TIMEOUT, socket.send(message))
        .await
        .map_err(|_| "飞书长连接写入超时")?
        .map_err(|_| "飞书长连接写入失败")
}

async fn listen(
    socket: &mut Socket,
    service: i32,
    config: SocketConfig,
    bot: &str,
    app_id: &str,
    on_message: &impl Fn(IncomingMessage) -> bool,
    on_card: &impl Fn(CardAction) -> Option<serde_json::Value>,
) -> Result<Infallible, &'static str> {
    let mut interval = ping_interval(config.ping_interval.unwrap_or(120));
    let mut ping_at = Instant::now();
    let mut last_received = ping_at;
    let mut fragments = Fragments::default();
    loop {
        tokio::select! {
            _ = sleep_until(last_received + interval * 2 + Duration::from_secs(10)) => {
                return Err("飞书长连接心跳超时");
            }
            _ = sleep_until(ping_at) => {
                send(socket, Message::Binary(Frame::ping(service).encode_to_vec().into())).await?;
                ping_at = Instant::now() + interval;
            }
            message = socket.next() => {
                last_received = Instant::now();
                match message {
                    Some(Ok(Message::Binary(data))) => {
                        let Ok(mut frame) = Frame::decode(data) else { continue };
                        match (frame.method, frame.header("type")) {
                            (0, Some("pong")) => {
                                if let Some(new_interval) = frame.payload.as_deref()
                                    .and_then(|payload| serde_json::from_slice::<SocketConfig>(payload).ok())
                                    .and_then(|config| config.ping_interval)
                                {
                                    interval = ping_interval(new_interval);
                                    ping_at = Instant::now() + interval;
                                }
                            }
                            // 卡片点击：应答里直接带提示和新卡片，飞书要求 3 秒内返回，回调里不能等网络
                            (1, Some("event" | "card")) => {
                                let Some(payload) = fragments.take_payload(&mut frame) else { continue };
                                if let Some(action) = parse_card_action(&payload, app_id) {
                                    frame.acknowledge(200, last_received, on_card(action));
                                    send(socket, Message::Binary(frame.encode_to_vec().into())).await?;
                                    continue;
                                }
                                // Only acknowledge successful admission. The callback must
                                // enqueue immediately so it never holds the socket open.
                                let admitted = parse_event(&payload, bot, app_id)
                                    .is_ok_and(|event| event.is_none_or(on_message));
                                frame.acknowledge(if admitted { 200 } else { 500 }, last_received, None);
                                send(socket, Message::Binary(frame.encode_to_vec().into())).await?;
                            }
                            _ => {}
                        }
                    }
                    Some(Ok(Message::Ping(_))) => {
                        // Tungstenite queues the WebSocket-level pong when it reads a ping.
                        timeout(WRITE_TIMEOUT, socket.flush()).await
                            .map_err(|_| "飞书长连接响应超时")?
                            .map_err(|_| "飞书长连接响应失败")?;
                    }
                    Some(Ok(Message::Close(_))) | None => return Err("飞书长连接已断开"),
                    Some(Err(_)) => return Err("飞书长连接读取失败"),
                    _ => {}
                }
            }
        }
    }
}

fn ping_interval(seconds: u64) -> Duration {
    Duration::from_secs(seconds.clamp(1, 300))
}

#[derive(Default)]
struct Fragments(HashMap<String, Batch>);

struct Batch {
    expires_at: Instant,
    parts: Vec<Option<Vec<u8>>>,
    bytes: usize,
}

impl Fragments {
    fn take_payload(&mut self, frame: &mut Frame) -> Option<Vec<u8>> {
        let sum = frame.header("sum").unwrap_or("1").parse::<usize>().ok()?;
        if sum == 1 {
            return Some(frame.payload.take().unwrap_or_default());
        }
        let seq = frame.header("seq")?.parse::<usize>().ok()?;
        if sum > 16 || seq >= sum {
            return None;
        }
        let message_id = frame
            .header("message_id")
            .filter(|id| !id.is_empty() && id.len() < 256)?
            .to_owned();
        let payload = frame.payload.take().unwrap_or_default();
        let now = Instant::now();
        self.0.retain(|_, batch| batch.expires_at > now);
        if self.0.len() >= 16 && !self.0.contains_key(&message_id) {
            return None;
        }
        let batch = self.0.entry(message_id.clone()).or_insert_with(|| Batch {
            expires_at: now + Duration::from_secs(5),
            parts: vec![None; sum],
            bytes: 0,
        });
        if batch.parts.len() != sum {
            return None;
        }
        let slot = &mut batch.parts[seq];
        if slot.is_none() {
            batch.bytes += payload.len();
            *slot = Some(payload);
        }
        if batch.bytes > MAX_PAYLOAD {
            self.0.remove(&message_id);
            return None;
        }
        if batch.parts.iter().any(Option::is_none) {
            return None;
        }
        self.0
            .remove(&message_id)
            .map(|batch| batch.parts.into_iter().flatten().flatten().collect())
    }
}

#[derive(Deserialize)]
struct EventEnvelope {
    schema: String,
    header: EventHeader,
    event: serde_json::Value,
}

#[derive(Deserialize)]
struct EventHeader {
    event_type: String,
    app_id: String,
    tenant_key: String,
}

#[derive(Deserialize)]
struct MessageEvent {
    sender: Sender,
    message: EventMessage,
}

#[derive(Deserialize)]
struct Sender {
    sender_type: String,
    sender_id: OpenId,
}

#[derive(Deserialize)]
struct OpenId {
    open_id: Option<String>,
    #[serde(default)]
    union_id: Option<String>,
}

#[derive(Deserialize)]
struct EventMessage {
    message_id: String,
    chat_id: String,
    chat_type: String,
    message_type: String,
    content: String,
    #[serde(default)]
    mentions: Option<Vec<Mention>>,
    #[serde(default)]
    parent_id: Option<String>,
    #[serde(default)]
    root_id: Option<String>,
    #[serde(default)]
    thread_id: Option<String>,
    /// 飞书以毫秒时间戳字符串给出。
    #[serde(default)]
    create_time: Option<String>,
}

#[derive(Deserialize)]
struct Mention {
    key: String,
    #[serde(default)]
    name: Option<String>,
    id: OpenId,
}

#[derive(Deserialize)]
struct TextContent {
    text: String,
}

fn parse_event(
    payload: &[u8],
    bot: &str,
    app_id: &str,
) -> serde_json::Result<Option<IncomingMessage>> {
    let envelope: EventEnvelope = serde_json::from_slice(payload)?;
    if envelope.schema != "2.0"
        || envelope.header.app_id != app_id
        || envelope.header.event_type != "im.message.receive_v1"
    {
        return Ok(None);
    }
    let event: MessageEvent = serde_json::from_value(envelope.event)?;
    let message = event.message;
    // 文档写 user / bot；消息列表接口里机器人是 app，两种都认
    let from_bot = matches!(event.sender.sender_type.as_str(), "bot" | "app");
    if !(event.sender.sender_type == "user" || from_bot)
        || !matches!(message.chat_type.as_str(), "p2p" | "group")
        || message.message_id.is_empty()
        || message.chat_id.is_empty()
        || envelope.header.tenant_key.is_empty()
    {
        return Ok(None);
    }
    // 其他机器人只在群里算数，私聊里机器人发来的一律不理
    if from_bot && message.chat_type != "group" {
        return Ok(None);
    }
    let sender_union_id = event.sender.sender_id.union_id.clone().filter(|id| !id.is_empty());
    let open_id = event.sender.sender_id.open_id.filter(|id| !id.is_empty());
    if open_id.as_deref() == Some(bot) {
        return Ok(None); // 自己发的消息永远不处理，防止循环
    }
    let Some(sender) = open_id.or_else(|| from_bot.then(|| "bot".to_string())) else {
        return Ok(None);
    };
    let mentions = message.mentions.unwrap_or_default();
    let bot_mention_keys: Vec<&str> = mentions
        .iter()
        .filter(|mention| mention.id.open_id.as_deref() == Some(bot))
        .map(|mention| mention.key.as_str())
        .collect();
    let names: Vec<(&str, &str)> = mentions
        .iter()
        .filter(|mention| mention.id.open_id.as_deref() != Some(bot))
        .filter_map(|mention| Some((mention.key.as_str(), mention.name.as_deref()?)))
        .filter(|(_, name)| !name.is_empty())
        .collect();
    let mention_union_ids: Vec<String> = mentions
        .iter()
        .filter_map(|mention| mention.id.union_id.clone())
        .filter(|id| !id.is_empty())
        .collect();
    let text = message_text(&message.message_type, &message.content, &bot_mention_keys, &names);
    let media = message_media(&message.message_id, &message.message_type, &message.content);
    let non_empty = |id: Option<String>| id.filter(|id| !id.is_empty());
    Ok(Some(IncomingMessage {
        message_id: message.message_id,
        chat_id: message.chat_id,
        sender_open_id: sender,
        sender_union_id,
        text,
        is_group: message.chat_type == "group",
        mentions_bot: !bot_mention_keys.is_empty(),
        message_type: message.message_type,
        parent_id: non_empty(message.parent_id),
        root_id: non_empty(message.root_id),
        create_time_ms: message
            .create_time
            .and_then(|value| value.parse().ok())
            .unwrap_or(0),
        mention_union_ids,
        from_bot,
        media,
        thread_id: non_empty(message.thread_id),
    }))
}

/// 卡片按钮点击事件（`card.action.trigger`）；不是这种事件返回 None。
fn parse_card_action(payload: &[u8], app_id: &str) -> Option<CardAction> {
    let e: EventEnvelope = serde_json::from_slice(payload).ok()?;
    if e.header.event_type != "card.action.trigger" || e.header.app_id != app_id {
        return None;
    }
    let operator = e.event.pointer("/operator/open_id").and_then(|v| v.as_str()).unwrap_or_default();
    Some(CardAction { operator_open_id: operator.into(), value: e.event.pointer("/action/value").cloned().unwrap_or_default() })
}

/// 消息里的图片、视频、文件。富文本里的按出现顺序；其他类型（合并转发、卡片等）没有。
fn message_media(message_id: &str, message_type: &str, content: &str) -> Vec<MediaRef> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(content) else { return Vec::new() };
    let one = |v: &serde_json::Value, field: &str, kind: MediaKind| {
        let key = v.get(field)?.as_str().filter(|k| !k.is_empty())?.to_string();
        let name = v.get("file_name").and_then(|n| n.as_str()).filter(|n| !n.is_empty()).map(String::from);
        Some(MediaRef { message_id: message_id.into(), key, kind, name })
    };
    match message_type {
        "image" => one(&v, "image_key", MediaKind::Image).into_iter().collect(),
        "media" => one(&v, "file_key", MediaKind::Video).into_iter().collect(),
        "file" => one(&v, "file_key", MediaKind::File).into_iter().collect(),
        "post" => {
            // 和 post_text 一样：可能按语言包了一层
            let body = if v.get("content").is_some() { Some(&v) } else { v.as_object().and_then(|l| l.values().find(|x| x.get("content").is_some())) };
            let rows = body.and_then(|b| b.get("content")).and_then(|c| c.as_array());
            rows.into_iter()
                .flatten()
                .flat_map(|row| row.as_array().into_iter().flatten())
                .filter_map(|e| match e.get("tag").and_then(|t| t.as_str()) {
                    Some("img") => one(e, "image_key", MediaKind::Image),
                    Some("media") => one(e, "file_key", MediaKind::Video),
                    _ => None,
                })
                .collect()
        }
        _ => Vec::new(),
    }
}

/// 消息接口（`GET im/v1/messages`）返回的一条；已撤回的返回 None。
fn sent_message(v: &serde_json::Value) -> Option<SentMessage> {
    let s = |p: &str| v.pointer(p).and_then(|x| x.as_str()).filter(|x| !x.is_empty());
    if v.get("deleted").and_then(|d| d.as_bool()) == Some(true) {
        return None;
    }
    let id = s("/message_id")?;
    Some(SentMessage {
        message_id: id.into(),
        sender_open_id: s("/sender/id").unwrap_or_default().into(),
        from_app: s("/sender/sender_type") == Some("app"),
        create_time_ms: s("/create_time").and_then(|t| t.parse().ok()).unwrap_or(0),
        thread_id: s("/thread_id").map(String::from),
        media: message_media(id, s("/msg_type").unwrap_or_default(), s("/body/content").unwrap_or_default()),
    })
}

/// 只有 text / post 抽取正文；其余类型给占位文本，让上层仍能识别「有人 @ 了机器人」。
/// 内容 JSON 坏掉时降级为 `[消息]`，不让整条事件解析失败（否则飞书会反复重推）。
fn message_text(
    message_type: &str,
    content: &str,
    bot_mention_keys: &[&str],
    names: &[(&str, &str)],
) -> String {
    match message_type {
        "text" => serde_json::from_str::<TextContent>(content)
            .map(|content| replace_mentions(&content.text, bot_mention_keys, names))
            .unwrap_or_else(|_| "[消息]".into()),
        "post" => serde_json::from_str(content)
            .map(|value| post_text(&value, bot_mention_keys))
            .unwrap_or_else(|_| "[消息]".into()),
        "image" => "[图片]".into(),
        "file" => "[文件]".into(),
        "audio" => "[语音]".into(),
        "media" => "[视频]".into(),
        "sticker" => "[表情]".into(),
        "merge_forward" => "[合并转发]".into(),
        "share_chat" => "[群名片]".into(),
        "share_user" => "[个人名片]".into(),
        "location" => "[位置]".into(),
        "interactive" => serde_json::from_str(content)
            .ok()
            .map(|value| card_text(&value, bot_mention_keys))
            .filter(|text| !text.is_empty())
            .unwrap_or_else(|| "[卡片]".into()),
        _ => "[消息]".into(),
    }
}

/// 卡片：事件里是 `{title, elements: [[元素…]…]}`，和富文本的 `{title, content}` 同一种二维结构，
/// 换成 `content` 复用 `post_text`（链接保留成「文字（链接）」，这样卡片里的下载链接也能拿到）。
fn card_text(content: &serde_json::Value, bot_mention_keys: &[&str]) -> String {
    let Some(rows) = content.get("elements").and_then(|v| v.as_array()) else {
        return String::new();
    };
    // 卡片的两栏字段是「名」「\n值」「名」「\n值」连着排：值和下一个字段名之间补换行，免得粘成「示例商家账号」
    let is_text = |e: &serde_json::Value| e.get("tag").and_then(|t| t.as_str()) == Some("text");
    let text_of = |e: &serde_json::Value| e.get("text").and_then(|t| t.as_str()).unwrap_or_default().to_string();
    let rows: Vec<serde_json::Value> = rows
        .iter()
        .map(|row| {
            let mut out: Vec<serde_json::Value> = Vec::new();
            for e in row.as_array().into_iter().flatten() {
                // 卡片特有的元素先换成文字：备注（里面一层元素）取文字，分割线写成 ---
                let e = &match e.get("tag").and_then(|t| t.as_str()) {
                    Some("note") => {
                        let t: String = e
                            .get("elements")
                            .and_then(|v| v.as_array())
                            .into_iter()
                            .flatten()
                            .filter_map(|i| i.get("text").and_then(|v| v.as_str()))
                            .collect();
                        serde_json::json!({"tag": "text", "text": t})
                    }
                    Some("hr") => serde_json::json!({"tag": "text", "text": "---"}),
                    _ => e.clone(),
                };
                if let Some(prev) = out.last() {
                    let (p, n) = (text_of(prev), text_of(e));
                    if is_text(prev) && is_text(e) && !p.ends_with(char::is_whitespace) && !n.starts_with(char::is_whitespace) {
                        out.push(serde_json::json!({"tag": "text", "text": "\n"}));
                    }
                }
                out.push(e.clone());
            }
            serde_json::Value::Array(out)
        })
        .collect();
    let mut body = serde_json::Map::new();
    if let Some(title) = content.get("title") {
        body.insert("title".into(), title.clone());
    }
    body.insert("content".into(), serde_json::Value::Array(rows));
    post_text(&serde_json::Value::Object(body), bot_mention_keys)
}

/// 富文本：逐段拼出纯文本，去掉 @机器人；其他人的 @ 用名字，图片 / 视频给占位。
fn post_text(content: &serde_json::Value, bot_mention_keys: &[&str]) -> String {
    // 事件里的 post 可能直接是 {title, content}，也可能按语言包一层 {zh_cn: {...}}。
    let body = if content.get("content").is_some() {
        content
    } else {
        content
            .as_object()
            .and_then(|languages| languages.values().find(|value| value.get("content").is_some()))
            .unwrap_or(content)
    };
    let paragraphs = body.get("content").and_then(|value| value.as_array());
    let mut lines = Vec::new();
    // 第一阶段遗留：标题、链接地址、md / 代码块原先被丢掉，Agent 看不到用户贴的文档链接和报错代码
    if let Some(title) = body.get("title").and_then(|t| t.as_str()).map(str::trim).filter(|t| !t.is_empty()) {
        lines.push(title.to_owned());
    }
    for paragraph in paragraphs.into_iter().flatten() {
        let mut line = String::new();
        for element in paragraph.as_array().into_iter().flatten() {
            let field = |name: &str| element.get(name).and_then(|value| value.as_str());
            match field("tag") {
                Some("text") => line.push_str(field("text").unwrap_or_default()),
                Some("a") => {
                    let text = field("text").unwrap_or_default();
                    let href = field("href").unwrap_or_default();
                    line.push_str(text);
                    if !href.is_empty() && href != text {
                        line.push_str(&format!("（{href}）"));
                    }
                }
                Some("md") => line.push_str(field("text").unwrap_or_default()),
                Some("code_block") => {
                    let lang = field("language").unwrap_or_default().to_ascii_lowercase();
                    line.push_str(&format!("\n```{lang}\n{}\n```\n", field("text").unwrap_or_default().trim_end()));
                }
                Some("at") => {
                    let key = field("user_id").unwrap_or_default();
                    if !bot_mention_keys.contains(&key) {
                        line.push('@');
                        line.push_str(field("user_name").filter(|n| !n.is_empty()).unwrap_or(key));
                    }
                }
                Some("img") => line.push_str("[图片]"),
                Some("media") => line.push_str("[视频]"),
                _ => {}
            }
        }
        lines.push(line.trim().to_owned());
    }
    lines.join("\n").trim().to_owned()
}

/// 全文处理 @：机器人的 key 去掉，有名字的其他 key 换成 `@名字`，其余原样保留。
fn replace_mentions(text: &str, bot_keys: &[&str], names: &[(&str, &str)]) -> String {
    let mut remaining = text;
    let mut result = String::with_capacity(text.len());
    while let Some((before, after)) = remaining.split_once("@_user_") {
        result.push_str(before);
        let digits = after.bytes().take_while(u8::is_ascii_digit).count();
        let marker_len = "@_user_".len() + digits;
        let marker = &remaining[before.len()..before.len() + marker_len];
        if bot_keys.contains(&marker) {
            // 机器人本身不进正文
        } else if let Some((_, name)) = names.iter().find(|(key, _)| *key == marker) {
            result.push('@');
            result.push_str(name);
        } else {
            result.push_str(marker);
        }
        remaining = &after[digits..];
    }
    result.push_str(remaining);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ping_encodes_required_zero_fields() {
        let bytes = Frame::ping(42).encode_to_vec();
        assert_eq!(
            bytes,
            b"\x08\x00\x10\x00\x18\x2a\x20\x00\x2a\x0c\x0a\x04type\x12\x04ping"
        );
    }

    #[test]
    fn accepts_only_feishu_wss_endpoints() {
        let valid = "wss://msg-frontier.feishu.cn/ws/v2?service_id=42&ticket=opaque";
        assert_eq!(validate_endpoint(valid).unwrap().1, 42);
        for invalid in [
            "ws://msg-frontier.feishu.cn/ws/v2?service_id=42",
            "wss://feishu.cn.example.com/ws/v2?service_id=42",
            "wss://msg-frontier.feishu.cn:444/ws/v2?service_id=42",
            "wss://user@msg-frontier.feishu.cn/ws/v2?service_id=42",
            "wss://msg-frontier.feishu.cn/ws/v2?service_id=0",
        ] {
            assert!(validate_endpoint(invalid).is_err());
        }
    }

    #[test]
    fn assembles_fragments_out_of_order_and_preserves_ack_headers() {
        fn part(seq: &str, payload: &[u8]) -> Frame {
            let headers = [("message_id", "event-id"), ("sum", "2"), ("seq", seq)]
                .into_iter()
                .map(|(key, value)| FrameHeader {
                    key: key.into(),
                    value: value.into(),
                })
                .collect();
            Frame {
                headers,
                payload: Some(payload.into()),
                seq_id: 12,
                log_id: 22,
                service: 32,
                method: 1,
                ..Frame::default()
            }
        }

        let mut fragments = Fragments::default();
        assert!(fragments.take_payload(&mut part("1", b"world")).is_none());
        let mut last = part("0", b"hello ");
        assert_eq!(
            fragments.take_payload(&mut last).as_deref(),
            Some(b"hello world".as_slice())
        );
        last.acknowledge(200, Instant::now(), None);
        assert_eq!(last.header("message_id"), Some("event-id"));
        assert_eq!(
            (last.seq_id, last.log_id, last.service, last.method),
            (12, 22, 32, 1)
        );
        let body: serde_json::Value =
            serde_json::from_slice(last.payload.as_deref().unwrap()).unwrap();
        assert_eq!(body["code"], 200);
    }

    #[test]
    fn matches_bot_open_id_and_preserves_literal_command_body() {
        let mut payload = json!({
            "schema": "2.0",
            "header": {
                "app_id": "cli_test",
                "tenant_key": "tenant",
                "event_type": "im.message.receive_v1"
            },
            "event": {
                "sender": {
                    "sender_type": "user",
                    "sender_id": { "open_id": "ou_user", "union_id": "on_user", "user_id": "u_user" }
                },
                "message": {
                    "message_id": "om_message",
                    "chat_id": "oc_group",
                    "chat_type": "group",
                    "message_type": "text",
                    "content": json!({"text": "@_user_1 /edit @_user_10\n# @_user_1  \n"}).to_string(),
                    "mentions": [
                        { "key": "@_user_1", "id": { "open_id": "ou_bot" } },
                        { "key": "@_user_10", "id": { "open_id": "ou_other" } }
                    ]
                }
            }
        });
        let message = parse_event(&serde_json::to_vec(&payload).unwrap(), "ou_bot", "cli_test")
            .unwrap()
            .unwrap();
        assert!(message.is_group && message.mentions_bot);
        assert_eq!(message.sender_open_id, "ou_user");
        assert_eq!(message.sender_union_id.as_deref(), Some("on_user"));
        assert_eq!(message.text, " /edit @_user_10\n#   \n");

        assert!(!message.from_bot);

        // 其他机器人发的群消息放进来、标 from_bot（要不要处理由分发层按机器人开关定）
        for kind in ["app", "bot"] {
            payload["event"]["sender"]["sender_type"] = json!(kind);
            let m = parse_event(&serde_json::to_vec(&payload).unwrap(), "ou_bot", "cli_test").unwrap().unwrap();
            assert!(m.from_bot, "{kind}");
        }
        // 机器人自己发的永远不要
        payload["event"]["sender"]["sender_id"]["open_id"] = json!("ou_bot");
        assert!(parse_event(&serde_json::to_vec(&payload).unwrap(), "ou_bot", "cli_test").unwrap().is_none());
        // 没有 open_id 的机器人消息照样收，发送人记 bot
        payload["event"]["sender"]["sender_id"] = json!({});
        assert_eq!(parse_event(&serde_json::to_vec(&payload).unwrap(), "ou_bot", "cli_test").unwrap().unwrap().sender_open_id, "bot");
        // 私聊里机器人发来的不理；未知发送者类型不理
        payload["event"]["message"]["chat_type"] = json!("p2p");
        assert!(parse_event(&serde_json::to_vec(&payload).unwrap(), "ou_bot", "cli_test").unwrap().is_none());
        payload["event"]["message"]["chat_type"] = json!("group");
        payload["event"]["sender"]["sender_type"] = json!("system");
        assert!(parse_event(&serde_json::to_vec(&payload).unwrap(), "ou_bot", "cli_test").unwrap().is_none());
    }

    /// 飞书 4xx 的响应体要带出错误码和原因：缺权限时点明，原因截断到 200 字；不是飞书格式不追加。
    #[test]
    fn feishu_error_detail_explains_missing_scope() {
        let body = r#"{"code":99991672,"msg":"Access denied. One of the following scopes is required: [im:chat:readonly, im:chat.members:read]."}"#;
        let d = feishu_error_detail(body).unwrap();
        assert!(d.starts_with("：飞书错误码 99991672（飞书应用缺少权限"), "{d}");
        assert!(d.contains("im:chat.members:read"), "{d}");
        let long = format!(r#"{{"code":1,"msg":"{}"}}"#, "长".repeat(500));
        assert_eq!(feishu_error_detail(&long).unwrap().chars().filter(|c| *c == '长').count(), 200);
        assert_eq!(feishu_error_detail("<html>bad gateway</html>"), None);
        assert_eq!(feishu_error_detail(r#"{"msg":"x"}"#), None);
    }

    /// 告警卡片（真实结构，内容换成示例值）：标题、字段、备注里的运行编号、`a` 元素里的下载链接都要拿到。
    #[test]
    fn interactive_card_text_keeps_fields_note_and_links() {
        let content = r#"{"title":"RPA 程序异常 · 示例应用","elements":[[{"tag":"text","text":"商家"},{"tag":"text","text":"\n示例商家"},{"tag":"text","text":"平台"},{"tag":"text","text":"\n示例平台"}],[{"tag":"hr"}],[{"tag":"text","text":"程序问题"}],[{"tag":"text","text":"· 示例店：列表「下一页」点击失败"}],[{"tag":"note","elements":[{"tag":"text","text":"运行编号 20261221-190121-demo_app-e9baa4ca"}]}],[{"tag":"text","text":"异常现场证据"}],[{"tag":"text","text":"· "},{"tag":"a","href":"https://example.oss.test/evidence.zip?Expires=1&Signature=x","text":"示例店 · 下载异常现场 #1"}]]}"#;
        let text = message_text("interactive", content, &[], &[]);
        assert!(text.starts_with("RPA 程序异常 · 示例应用\n商家\n示例商家\n平台\n示例平台"), "{text}");
        assert!(text.contains("\n---\n程序问题\n· 示例店：列表「下一页」点击失败"), "{text}");
        assert!(text.contains("运行编号 20261221-190121-demo_app-e9baa4ca"), "{text}");
        assert!(text.contains("· 示例店 · 下载异常现场 #1（https://example.oss.test/evidence.zip?Expires=1&Signature=x）"), "{text}");
        assert_eq!(message_text("interactive", "{}", &[], &[]), "[卡片]", "认不出的卡片退回占位");
        assert_eq!(message_text("interactive", "not json", &[], &[]), "[卡片]");
    }

    #[test]
    fn parse_event_collects_mention_union_ids() {
        let payload = json!({
            "schema": "2.0",
            "header": { "app_id": "cli_test", "tenant_key": "tenant", "event_type": "im.message.receive_v1" },
            "event": {
                "sender": {
                    "sender_type": "user",
                    "sender_id": { "open_id": "ou_user", "union_id": "on_user" }
                },
                "message": {
                    "message_id": "om_message",
                    "chat_id": "oc_group",
                    "chat_type": "group",
                    "message_type": "text",
                    "content": json!({"text": "@_user_1 @_user_2 @_user_3 hi"}).to_string(),
                    "mentions": [
                        { "key": "@_user_1", "id": { "open_id": "ou_bot" } },
                        { "key": "@_user_2", "id": { "open_id": "ou_a", "union_id": "on_a" } },
                        { "key": "@_user_3", "id": { "open_id": "ou_b", "union_id": "on_b" } }
                    ]
                }
            }
        });
        let m = parse_event(&serde_json::to_vec(&payload).unwrap(), "ou_bot", "cli_test")
            .unwrap()
            .unwrap();
        assert_eq!(m.mention_union_ids, vec!["on_a".to_string(), "on_b".to_string()]);
    }

    #[test]
    fn collects_media_from_every_message_kind() {
        let keys = |ty: &str, c: serde_json::Value| message_media("om_1", ty, &c.to_string()).into_iter().map(|m| (m.key, m.kind, m.name)).collect::<Vec<_>>();
        assert_eq!(keys("image", json!({"image_key": "img_1"})), vec![("img_1".into(), MediaKind::Image, None)]);
        assert_eq!(keys("media", json!({"file_key": "f1", "image_key": "cover", "file_name": "录屏.mp4"})), vec![("f1".into(), MediaKind::Video, Some("录屏.mp4".into()))], "封面不算素材");
        assert_eq!(keys("file", json!({"file_key": "f2", "file_name": "a.zip"})), vec![("f2".into(), MediaKind::File, Some("a.zip".into()))]);
        let rows = json!([[{"tag": "at", "user_id": "@_user_1"}, {"tag": "text", "text": "做视频"}], [{"tag": "img", "image_key": "i1"}], [{"tag": "media", "file_key": "v1", "image_key": "c"}, {"tag": "img", "image_key": "i2"}]]);
        for c in [json!({"title": "", "content": rows}), json!({"zh_cn": {"content": rows}})] {
            assert_eq!(keys("post", c).into_iter().map(|k| k.0).collect::<Vec<_>>(), vec!["i1", "v1", "i2"]);
        }
        assert!(message_media("om_1", "text", r#"{"text":"hi"}"#).is_empty());
        assert!(message_media("om_1", "image", "坏的").is_empty());
    }

    #[test]
    fn parses_card_click_and_ack_carries_reply() {
        let p = json!({
            "schema": "2.0",
            "header": { "app_id": "cli_test", "tenant_key": "t", "event_type": "card.action.trigger" },
            "event": { "operator": { "open_id": "ou_a", "union_id": "on_a" }, "token": "c-x", "action": { "tag": "interactive_container", "value": { "choice": "c1", "option": "dark" } }, "context": { "open_message_id": "om_1", "open_chat_id": "oc_1" } }
        });
        let raw = serde_json::to_vec(&p).unwrap();
        let a = parse_card_action(&raw, "cli_test").unwrap();
        assert_eq!((a.operator_open_id.as_str(), a.value["option"].as_str()), ("ou_a", Some("dark")));
        assert!(parse_card_action(&raw, "cli_other").is_none());
        assert!(parse_event(&raw, "ou_bot", "cli_test").unwrap().is_none(), "不会当成消息");
        let mut f = Frame::default();
        f.acknowledge(200, Instant::now(), Some(json!({ "toast": { "content": "好" } })));
        let ack: serde_json::Value = serde_json::from_slice(f.payload.as_deref().unwrap()).unwrap();
        let data = base64::engine::general_purpose::STANDARD.decode(ack["data"].as_str().unwrap()).unwrap();
        assert_eq!(serde_json::from_slice::<serde_json::Value>(&data).unwrap()["toast"]["content"], "好");
    }

    #[test]
    fn reads_history_message_and_skips_deleted() {
        let mut v = json!({ "message_id": "om_1", "msg_type": "image", "create_time": "1763548800123", "deleted": false, "thread_id": "omt_1", "sender": { "id": "ou_a", "id_type": "open_id", "sender_type": "user" }, "body": { "content": "{\"image_key\":\"i1\"}" } });
        let m = sent_message(&v).unwrap();
        assert_eq!((m.sender_open_id.as_str(), m.create_time_ms, m.thread_id.as_deref(), m.media.len(), m.from_app), ("ou_a", 1763548800123, Some("omt_1"), 1, false));
        v["deleted"] = json!(true);
        assert!(sent_message(&v).is_none());
    }

    fn fixture(raw: &str) -> Option<IncomingMessage> {
        parse_event(raw.as_bytes(), "ou_bot", "cli_test").unwrap()
    }

    #[test]
    fn parses_text_mention_fixture() {
        let m = fixture(include_str!("../../tests/fixtures/feishu/text_mention.json")).unwrap();
        assert!(m.mentions_bot && m.is_group);
        assert_eq!(m.message_type, "text");
        assert_eq!(m.text.trim(), "订单 123 查不到");
        assert_eq!(m.create_time_ms, 1763548800123);
        assert_eq!((m.parent_id, m.root_id), (None, None));
    }

    #[test]
    fn parses_post_with_mention() {
        let m = fixture(include_str!("../../tests/fixtures/feishu/post_mention.json")).unwrap();
        assert!(m.mentions_bot);
        assert_eq!(m.message_type, "post");
        // 链接文字后带上地址（第一阶段遗留：原先 href 被丢掉）
        assert_eq!(m.text, "帮看下这个订单\n详情见 工单（https://example.test/t/1）[图片]");
    }

    #[test]
    fn post_keeps_title_markdown_and_code_block() {
        let content = serde_json::json!({
            "zh_cn": {
                "title": "线上报错",
                "content": [
                    [{"tag": "at", "user_id": "@_user_1"}, {"tag": "md", "text": "**订单 123** 查不到"}],
                    [{"tag": "code_block", "language": "JSON", "text": "{\"code\": 500}\n"}],
                    [{"tag": "a", "text": "https://x.test/a", "href": "https://x.test/a"}, {"tag": "hr"}]
                ]
            }
        });
        let text = post_text(&content, &["@_user_1"]);
        assert_eq!(text, "线上报错\n**订单 123** 查不到\n```json\n{\"code\": 500}\n```\nhttps://x.test/a");
    }

    #[test]
    fn parses_reply_parent_id() {
        let m = fixture(include_str!("../../tests/fixtures/feishu/reply_text.json")).unwrap();
        assert_eq!(m.parent_id.as_deref(), Some("om_parent"));
        assert_eq!(m.root_id.as_deref(), Some("om_root"));
    }

    #[test]
    fn image_message_with_mention_in_group_is_accepted() {
        let m = fixture(include_str!("../../tests/fixtures/feishu/image_mention.json")).unwrap();
        assert!(m.mentions_bot && m.is_group);
        assert_eq!(m.message_type, "image");
        assert_eq!(m.text, "[图片]");
    }

    #[test]
    fn merge_forward_is_accepted() {
        let m = fixture(include_str!("../../tests/fixtures/feishu/merge_forward.json")).unwrap();
        assert_eq!(m.message_type, "merge_forward");
        assert_eq!(m.text, "[合并转发]");
    }

    #[test]
    fn bot_sender_is_ignored() {
        assert!(fixture(include_str!("../../tests/fixtures/feishu/bot_sender.json")).is_none());
    }

    #[tokio::test]
    async fn downloads_media_and_stops_when_too_big() {
        let (base, seen) = mock_feishu("0123456789").await;
        let client = Client::with_base_url(Config { app_id: "cli_test".into(), app_secret: "secret".into() }, &base);
        let d = tempfile::tempdir().unwrap();
        let mut m = MediaRef { message_id: "om_1".into(), key: "img_v3/x".into(), kind: MediaKind::Image, name: None };
        assert_eq!(client.download(&m, &d.path().join("a"), 10).await, Ok(10));
        assert_eq!(std::fs::read(d.path().join("a")).unwrap(), b"0123456789");
        assert!(client.download(&m, &d.path().join("b"), 9).await.unwrap_err().starts_with("超过"));
        m.kind = MediaKind::Video;
        client.download(&m, &d.path().join("c"), 10).await.unwrap();
        let reqs: Vec<String> = seen.lock().unwrap().iter().map(|r| r.lines().next().unwrap().to_string()).collect();
        assert!(reqs.iter().any(|r| r.contains("/messages/om_1/resources/img_v3%2Fx?type=image")), "{reqs:?}");
        assert!(reqs.iter().any(|r| r.contains("type=file")), "视频按 file 下载");
    }

    #[tokio::test]
    async fn reads_message_and_recent_messages() {
        let (base, seen) = mock_feishu(r#"{"code":0,"data":{"items":[{"message_id":"om_1","msg_type":"image","create_time":"5000","sender":{"id":"ou_a","sender_type":"user"},"body":{"content":"{\"image_key\":\"i1\"}"}}]}}"#).await;
        let client = Client::with_base_url(Config { app_id: "cli_test".into(), app_secret: "secret".into() }, &base);
        assert_eq!(client.message("om_1").await.unwrap().unwrap().media[0].key, "i1");
        assert!(client.message("om_2").await.unwrap().is_none());
        assert_eq!(client.recent_messages(None, "oc_1", 1_000, 5_999).await.unwrap().len(), 1);
        client.recent_messages(Some("omt_1"), "oc_1", 1_000, 5_999).await.unwrap();
        let reqs = seen.lock().unwrap().join("\n");
        assert!(reqs.contains("container_id_type=chat&container_id=oc_1&start_time=1&end_time=6"), "{reqs}");
        assert!(reqs.contains("container_id_type=thread&container_id=omt_1"));
    }

    /// 起一个本地 HTTP 服务：令牌接口和回复接口各回一个固定 JSON，并记录收到的请求行。
    async fn mock_feishu(reply_body: &'static str) -> (String, Arc<std::sync::Mutex<Vec<String>>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = seen.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else { return };
                let log = log.clone();
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 4096];
                    loop {
                        let n = stream.read(&mut chunk).await.unwrap_or(0);
                        if n == 0 { return; }
                        buf.extend_from_slice(&chunk[..n]);
                        let text = String::from_utf8_lossy(&buf).into_owned();
                        let Some(head_end) = text.find("\r\n\r\n") else { continue };
                        let length = text[..head_end].lines()
                            .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0)))
                            .unwrap_or(0);
                        if buf.len() >= head_end + 4 + length { break; }
                    }
                    let text = String::from_utf8_lossy(&buf).into_owned();
                    let line = text.lines().next().unwrap_or_default().to_owned();
                    let body = if line.contains("tenant_access_token") {
                        r#"{"code":0,"tenant_access_token":"t-x","expire":7200}"#
                    } else {
                        reply_body
                    };
                    // 记整个请求（请求行打头，后面是头和请求体），测试按需检查请求体
                    log.lock().unwrap().push(text);
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(), body
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                });
            }
        });
        (base, seen)
    }

    #[tokio::test]
    async fn user_id_by_email_posts_emails_and_reads_user_id() {
        let (base, seen) = mock_feishu(r#"{"code":0,"data":{"user_list":[{"email":"a@x.com","user_id":"on_a"}]}}"#).await;
        let client = Client::with_base_url(Config { app_id: "cli_test".into(), app_secret: "secret".into() }, &base);
        assert_eq!(client.user_id_by_email(" a@x.com ", "union_id").await.unwrap().as_deref(), Some("on_a"));
        let reqs = seen.lock().unwrap().clone();
        let r = reqs.iter().find(|l| l.starts_with("POST /open-apis/contact/v3/users/batch_get_id?user_id_type=union_id")).expect("请求了 batch_get_id");
        assert!(r.contains(r#""emails":["a@x.com"]"#), "{r}");
        assert!(client.user_id_by_email("", "union_id").await.unwrap_err().contains("没有邮箱"));
    }

    #[tokio::test]
    async fn user_id_by_email_missing_user_and_missing_permission() {
        let (base, _) = mock_feishu(r#"{"code":0,"data":{"user_list":[{"email":"a@x.com"}]}}"#).await;
        let client = Client::with_base_url(Config { app_id: "cli_test".into(), app_secret: "secret".into() }, &base);
        assert_eq!(client.user_id_by_email("a@x.com", "union_id").await.unwrap(), None, "不在可用范围：没有 user_id");
        let (base, _) = mock_feishu(r#"{"code":99991672,"msg":"Access denied"}"#).await;
        let client = Client::with_base_url(Config { app_id: "cli_test".into(), app_secret: "secret".into() }, &base);
        assert!(client.user_id_by_email("a@x.com", "union_id").await.unwrap_err().contains("contact:user.id:readonly"));
    }

    #[tokio::test]
    async fn reply_returns_new_message_id() {
        let (base, seen) = mock_feishu(r#"{"code":0,"data":{"message_id":"om_new"}}"#).await;
        let client = Client::with_base_url(
            Config { app_id: "cli_test".into(), app_secret: "secret".into() },
            &base,
        );
        let id = client.reply("om_origin", "收到").await.unwrap();
        assert_eq!(id.as_deref(), Some("om_new"));
        let lines = seen.lock().unwrap().clone();
        assert!(lines.iter().any(|l| l.starts_with("POST /open-apis/im/v1/messages/om_origin/reply")), "{lines:?}");
    }

    #[tokio::test]
    async fn topic_messages_are_answered_in_thread_and_fall_back_when_rejected() {
        let config = || Config { app_id: "cli_test".into(), app_secret: "secret".into() };
        let in_thread = |seen: &Arc<std::sync::Mutex<Vec<String>>>| -> Vec<bool> {
            seen.lock().unwrap().iter().filter(|r| r.contains("/reply ")).map(|r| r.contains("\"reply_in_thread\":true")).collect()
        };
        let (base, seen) = mock_feishu(r#"{"code":0,"data":{"message_id":"om_new"}}"#).await;
        let client = Client::with_base_url(config(), &base);
        client.use_topic("om_group");
        client.reply("om_group", "a").await.unwrap();
        client.reply_card("om_group", &json!({})).await.unwrap();
        client.reply("om_p2p", "b").await.unwrap();
        assert_eq!(in_thread(&seen), [true, true, false]);
        // 飞书拒绝话题回复：换普通回复再发一次
        let (base, seen) = mock_feishu(r#"{"code":230071}"#).await;
        let client = Client::with_base_url(config(), &base);
        client.use_topic("om_group");
        assert!(client.reply("om_group", "a").await.is_err());
        assert_eq!(in_thread(&seen), [true, false]);
    }

    #[tokio::test]
    async fn reply_card_posts_interactive_card_body() {
        let (base, seen) = mock_feishu(r#"{"code":0,"data":{"message_id":"om_card"}}"#).await;
        let client = Client::with_base_url(
            Config { app_id: "cli_test".into(), app_secret: "secret".into() },
            &base,
        );
        let card = json!({
            "config": { "wide_screen_mode": true },
            "header": { "template": "blue", "title": { "tag": "plain_text", "content": "代码审查 demo-service #29，3 项发现" } },
            "elements": [{ "tag": "markdown", "content": "【代码审查】demo-service #29" }],
        });
        let id = client.reply_card("om_origin", &card).await.unwrap();
        assert_eq!(id.as_deref(), Some("om_card"));
        let reqs = seen.lock().unwrap().clone();
        let req = reqs
            .iter()
            .find(|r| r.starts_with("POST /open-apis/im/v1/messages/om_origin/reply"))
            .unwrap_or_else(|| panic!("没有发回复请求：{reqs:?}"));
        let body: serde_json::Value = serde_json::from_str(req.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(body["msg_type"], "interactive");
        // content 是卡片 JSON 的字符串，解出来和传入的卡片一致
        let content: serde_json::Value = serde_json::from_str(body["content"].as_str().unwrap()).unwrap();
        assert_eq!(content, card);
        assert_eq!(content["header"]["template"], "blue");
        assert!(body.get("reply_in_thread").is_none(), "普通回复不进话题");
        client.reply_card_in_thread("om_topic", &card).await.unwrap();
        let reqs = seen.lock().unwrap().clone();
        let req = reqs.iter().find(|r| r.starts_with("POST /open-apis/im/v1/messages/om_topic/reply")).unwrap();
        let body: serde_json::Value = serde_json::from_str(req.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(body["reply_in_thread"], true);
        // 不合法的消息 id 不发请求
        assert!(client.reply_card("om/../x", &card).await.is_err());
    }

    #[test]
    fn backoff_doubles_from_1s_capped_at_60s() {
        let secs: Vec<u64> = (0..9).map(|n| backoff(n).as_secs()).collect();
        assert_eq!(secs, [1, 2, 4, 8, 16, 32, 60, 60, 60]);
        assert_eq!(backoff(u32::MAX).as_secs(), 60);
    }

    fn text_event(content: &str, mentions: serde_json::Value) -> Vec<u8> {
        serde_json::to_vec(&json!({
            "schema": "2.0",
            "header": { "app_id": "cli_test", "tenant_key": "t", "event_type": "im.message.receive_v1" },
            "event": {
                "sender": { "sender_type": "user", "sender_id": { "open_id": "ou_user" } },
                "message": {
                    "message_id": "om_m", "chat_id": "oc_g", "chat_type": "group",
                    "message_type": "text", "content": content, "mentions": mentions
                }
            }
        }))
        .unwrap()
    }

    #[test]
    fn text_multiline_mentions_stripped_and_named() {
        let content = json!({"text": "订单查不到\n@_user_1 帮 @_user_2 看下 @_user_3"}).to_string();
        let mentions = json!([
            { "key": "@_user_1", "id": { "open_id": "ou_bot" }, "name": "查bug" },
            { "key": "@_user_2", "id": { "open_id": "ou_other" }, "name": "李四" },
            { "key": "@_user_3", "id": { "open_id": "ou_x" } }
        ]);
        let m = parse_event(&text_event(&content, mentions), "ou_bot", "cli_test").unwrap().unwrap();
        assert!(m.mentions_bot);
        assert_eq!(m.text, "订单查不到\n 帮 @李四 看下 @_user_3");
    }

    #[test]
    fn malformed_text_content_degrades_to_placeholder() {
        let m = parse_event(&text_event("not json", json!([])), "ou_bot", "cli_test")
            .unwrap()
            .unwrap();
        assert_eq!(m.text, "[消息]");
        let mut payload: serde_json::Value =
            serde_json::from_slice(&text_event("{}", json!([]))).unwrap();
        payload["event"]["message"]["message_type"] = json!("post");
        payload["event"]["message"]["content"] = json!("{broken");
        let m = parse_event(&serde_json::to_vec(&payload).unwrap(), "ou_bot", "cli_test")
            .unwrap()
            .unwrap();
        assert_eq!(m.text, "[消息]");
    }

    #[test]
    fn upload_timeout_scales() {
        assert_eq!(upload_timeout(0), Duration::from_secs(60));
        assert_eq!(upload_timeout(10 * 1024 * 1024), Duration::from_secs(120));
        assert_eq!(upload_timeout(25 * 1024 * 1024), Duration::from_secs(240));
    }

    #[test]
    fn multipart_image_body_has_image_type() {
        let body = build_multipart_image("B2", "cover.png", b"\x89PNG");
        let text = String::from_utf8_lossy(&body);
        assert!(text.contains("--B2\r\nContent-Disposition: form-data; name=\"image_type\"\r\n\r\nmessage\r\n"));
        assert!(text.contains("name=\"image\"; filename=\"cover.png\""));
        assert!(text.ends_with("\r\n--B2--\r\n"));
    }

    #[test]
    fn feishu_file_type_maps_extensions() {
        assert_eq!(feishu_file_type("sales.xlsx"), "xls");
        assert_eq!(feishu_file_type("report.XLS"), "xls");
        assert_eq!(feishu_file_type("spec.pdf"), "pdf");
        assert_eq!(feishu_file_type("doc.docx"), "doc");
        assert_eq!(feishu_file_type("deck.pptx"), "ppt");
        assert_eq!(feishu_file_type("export.csv"), "stream");
        assert_eq!(feishu_file_type("noext"), "stream");
    }

    #[test]
    fn multipart_file_body_contains_fields_and_bytes() {
        let body = build_multipart_file("B1", "xls", "11月销售.xlsx", b"PK\x03\x04");
        let text = String::from_utf8_lossy(&body);
        assert!(text.contains("--B1\r\nContent-Disposition: form-data; name=\"file_type\"\r\n\r\nxls\r\n"));
        assert!(text.contains("name=\"file_name\"\r\n\r\n11月销售.xlsx\r\n"));
        assert!(text.contains("name=\"file\"; filename=\"11月销售.xlsx\"\r\nContent-Type: application/octet-stream\r\n\r\nPK\x03\x04\r\n--B1--\r\n"));
    }
}

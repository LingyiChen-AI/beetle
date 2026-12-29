//! 让用户在飞书卡片上点选（通用能力，出视频的机器人用它选风格）。
//!
//! Agent 把标题、选项写进环境变量 `BEETLE_CHOICE_FILE` 指向的文件后结束；客户端发卡片、等点击，点了再接着做。
//! 等待期间不占运行名额。按钮里只有「选择编号 + 选项编号」，其余内容以本机 `<data>/choices/<编号>.json` 为准，重启后仍能点。
//! 只有发起人能点，第一次点击生效，24 小时没选就过期。

use crate::feishu::transport::IncomingMessage;
use crate::materials::Materials;
use crate::platform::paths;
use crate::store::config::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// 多久没选就失效。
pub const EXPIRE_MS: i64 = 24 * 3600 * 1000;
/// 选择记录保留多久（过期后再点还能给出「已过期」的提示）。
const KEEP: std::time::Duration = std::time::Duration::from_secs(7 * 24 * 3600);
const MAX_OPTIONS: usize = 20;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChoiceOption {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub desc: String,
    /// 预览图的本机路径（Agent 写的）。
    #[serde(default)]
    pub image: Option<String>,
    /// 点了之后交给 Agent 的话；空 = 用名字。
    #[serde(default)]
    pub prompt: String,
    /// 上传到飞书后的图片 key（客户端填）。
    #[serde(default)]
    pub image_key: Option<String>,
}

/// Agent 写的选择文件。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChoiceRequest {
    pub title: String,
    #[serde(default)]
    pub note: String,
    pub options: Vec<ChoiceOption>,
    /// 「你帮我选」这类兜底选项，单独放在最下面。
    #[serde(default)]
    pub fallback: Option<ChoiceOption>,
}

/// 保存在本机的一次选择。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChoiceRecord {
    pub id: String,
    pub bot_id: String,
    pub created_ms: i64,
    /// 原始触发消息：点击后的结果仍回复在它下面，会话接不上时也靠它重来。
    pub msg: IncomingMessage,
    pub engine: Engine,
    pub session_id: Option<String>,
    pub request: ChoiceRequest,
    #[serde(default)]
    pub materials: Materials,
    #[serde(default)]
    pub picked: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Claim {
    Picked(Box<ChoiceRecord>),
    /// 已经选过：附上记录，好把卡片刷新成「已选」。
    Already(Box<ChoiceRecord>),
    NotOwner,
    Expired,
    Unknown,
}

static LOCK: Mutex<()> = Mutex::new(());

fn dir() -> PathBuf {
    paths::data_dir().join("choices")
}

fn file(id: &str) -> Option<PathBuf> {
    let ok = !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    ok.then(|| dir().join(format!("{id}.json")))
}

/// 卡片里的文字：去掉会被当成 Markdown / @ 标签的符号，截到 `max` 个字。
pub fn plain(s: &str, max: usize) -> String {
    let t: String = s.chars().filter(|c| !matches!(c, '<' | '>' | '*' | '`' | '[' | ']' | '~') && !c.is_control()).collect();
    t.trim().chars().take(max).collect()
}

impl ChoiceRequest {
    /// 读 Agent 写的文件；文件不存在返回 `Ok(None)`。编号为空、重复或选项太少太多都算格式不对。
    pub fn load(path: &Path) -> Result<Option<ChoiceRequest>, String> {
        let bytes = match std::fs::read(path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("读取选择文件失败：{e}")),
        };
        let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
        let mut r: ChoiceRequest = serde_json::from_slice(bytes).map_err(|e| format!("选择文件不是约定的格式：{e}"))?;
        if !(2..=MAX_OPTIONS).contains(&r.options.len()) {
            return Err(format!("选项要有 2～{MAX_OPTIONS} 个，实际 {} 个", r.options.len()));
        }
        r.title = plain(&r.title, 60);
        r.note = plain(&r.note, 120);
        let mut seen = std::collections::HashSet::new();
        for o in r.options.iter_mut().chain(r.fallback.iter_mut()) {
            o.name = plain(&o.name, 30);
            o.desc = plain(&o.desc, 60);
            o.image_key = None;
            if o.id.is_empty() || o.id.len() > 64 || o.name.is_empty() || !seen.insert(o.id.clone()) {
                return Err(format!("选项编号或名字为空、过长或重复：「{}」", o.id));
            }
        }
        Ok(Some(r))
    }

    pub fn find(&self, id: &str) -> Option<&ChoiceOption> {
        self.options.iter().chain(self.fallback.iter()).find(|o| o.id == id)
    }
}

/// 卡片停在哪一步。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CardState {
    Waiting,
    /// 已选；`ahead` 是前面还有几个任务，None = 马上开始。
    Picked { ahead: Option<usize> },
    /// 已选过，之后又点了一次（不知道现在排到哪）。
    Done,
    Expired,
}

fn md(s: &str) -> Value {
    json!({ "tag": "markdown", "content": s })
}

fn grey(s: &str) -> Value {
    json!({ "tag": "markdown", "content": format!("<font color='grey'>{s}</font>"), "text_size": "notation" })
}

fn image(o: &ChoiceOption) -> Option<Value> {
    let key = o.image_key.as_deref()?;
    Some(json!({
        "tag": "img", "img_key": key, "alt": { "tag": "plain_text", "content": o.name },
        "scale_type": "crop_center", "size": "16:9", "corner_radius": "6px", "preview": false
    }))
}

impl ChoiceRecord {
    pub fn new(bot_id: &str, msg: IncomingMessage, engine: Engine, session_id: Option<String>, request: ChoiceRequest, materials: Materials, now_ms: i64) -> Self {
        ChoiceRecord { id: uuid::Uuid::new_v4().simple().to_string(), bot_id: bot_id.into(), created_ms: now_ms, msg, engine, session_id, request, materials, picked: None }
    }

    /// 标题下面那行灰字：Agent 的说明 + 收到了多少素材。
    fn note(&self) -> String {
        [self.request.note.clone(), self.materials.summary()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ")
    }

    fn tap(&self, option: &str, elements: Vec<Value>, padding: &str) -> Value {
        json!({
            "tag": "interactive_container", "width": "fill", "has_border": true, "border_color": "grey-300", "corner_radius": "10px",
            "padding": padding, "vertical_spacing": "4px",
            "behaviors": [{ "type": "callback", "value": { "choice": self.id, "option": option } }],
            "elements": elements
        })
    }

    pub fn card(&self, state: CardState) -> Value {
        let mut body: Vec<Value> = Vec::new();
        match state {
            CardState::Waiting => {
                body.push(json!({ "tag": "markdown", "content": format!("**{}**", self.request.title), "text_size": "heading" }));
                if !self.note().is_empty() {
                    body.push(grey(&self.note()));
                }
                body.extend(self.materials.problems.iter().map(|p| grey(&format!("没收到：{p}"))));
                for pair in self.request.options.chunks(2) {
                    let mut cols: Vec<Value> = pair
                        .iter()
                        .map(|o| {
                            let mut els: Vec<Value> = image(o).into_iter().collect();
                            els.push(md(&format!("**{}**", o.name)));
                            if !o.desc.is_empty() {
                                els.push(grey(&o.desc));
                            }
                            json!({ "tag": "column", "width": "weighted", "weight": 1, "elements": [self.tap(&o.id, els, "8px 8px 10px 8px")] })
                        })
                        .collect();
                    if cols.len() == 1 && self.request.options.len() > 1 {
                        // 单数个时补一个空列，最后一块不会突然变成两倍宽
                        cols.push(json!({ "tag": "column", "width": "weighted", "weight": 1, "elements": [] }));
                    }
                    body.push(json!({ "tag": "column_set", "flex_mode": "stretch", "horizontal_spacing": "12px", "columns": cols }));
                }
                if let Some(f) = &self.request.fallback {
                    let text = json!({ "tag": "markdown", "content": f.name, "text_align": "center" });
                    body.push(self.tap(&f.id, vec![text], "8px 12px 8px 12px"));
                }
            }
            CardState::Expired => body.push(md(&format!("**{}**\n<font color='grey'>超过 24 小时没有选，已失效。需要的话重新 @ 我。</font>", self.request.title))),
            CardState::Picked { .. } | CardState::Done => {
                let o = self.picked.as_deref().and_then(|p| self.request.find(p));
                body.extend(o.and_then(image));
                let name = o.map(|o| o.name.as_str()).unwrap_or_default();
                let tail = match state {
                    CardState::Picked { ahead: Some(n) } => format!("，前面还有 {n} 个任务，排队中"),
                    CardState::Picked { ahead: None } => "，开始制作".to_string(),
                    _ => String::new(),
                };
                body.push(md(&format!("**已选「{name}」{tail}**")));
                if !self.note().is_empty() {
                    body.push(grey(&self.note()));
                }
            }
        }
        json!({
            "schema": "2.0",
            "config": { "update_multi": true, "width_mode": "default", "summary": { "content": self.request.title } },
            "body": { "vertical_spacing": "12px", "padding": "16px 16px 16px 16px", "elements": body }
        })
    }

    /// 卡片发不出去时的文字版。
    pub fn fallback_text(&self) -> String {
        let mut s = self.request.title.clone();
        if !self.note().is_empty() {
            s.push_str(&format!("（{}）", self.note()));
        }
        s.push_str("，回复这条消息并 @ 我，写上名字就行：");
        for (i, o) in self.request.options.iter().enumerate() {
            s.push_str(&format!("\n{}. {}{}", i + 1, o.name, if o.desc.is_empty() { String::new() } else { format!("：{}", o.desc) }));
        }
        if let Some(f) = &self.request.fallback {
            s.push_str(&format!("\n也可以回「{}」", f.name));
        }
        for p in &self.materials.problems {
            s.push_str(&format!("\n没收到：{p}"));
        }
        s
    }

    /// 点击后追加给 Agent 的说明（可信文本）。
    pub fn picked_note(&self) -> String {
        let Some(o) = self.picked.as_deref().and_then(|p| self.request.find(p)) else { return String::new() };
        let prompt = if o.prompt.trim().is_empty() { o.name.clone() } else { plain(&o.prompt, 500) };
        format!(
            "你之前给用户发了选择卡片「{}」，用户点了「{}」（编号 {}）：{prompt}。\n\
             这个问题已经有答案，不要再问同一个问题，按这个选择把上面那条触发消息的需求做完。",
            self.request.title, o.name, o.id
        )
    }

    pub fn save(&self) -> Result<(), String> {
        let path = file(&self.id).ok_or("选择编号不合法")?;
        let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        self.write(&path)
    }

    fn write(&self, path: &Path) -> Result<(), String> {
        std::fs::create_dir_all(dir()).map_err(|e| format!("创建选择目录失败：{e}"))?;
        let text = serde_json::to_vec_pretty(self).map_err(|e| format!("序列化选择失败：{e}"))?;
        // 先写临时文件再改名：写到一半退出也不会留下坏文件
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, text).and_then(|_| std::fs::rename(&tmp, path)).map_err(|e| format!("保存选择失败：{e}"))
    }
}

pub fn remove(id: &str) {
    if let Some(p) = file(id) {
        let _ = std::fs::remove_file(p);
    }
}

/// 处理一次点击：校验并记下选中的选项。整个过程在一把锁里，连点、飞书重推都只有第一次返回 `Picked`。
pub fn claim(id: &str, option: &str, bot_id: &str, operator_open_id: &str, now_ms: i64) -> Result<Claim, String> {
    let Some(path) = file(id) else { return Ok(Claim::Unknown) };
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Claim::Unknown),
        Err(e) => return Err(format!("读取选择失败：{e}")),
    };
    let mut rec: ChoiceRecord = serde_json::from_slice(&bytes).map_err(|e| format!("选择记录损坏：{e}"))?;
    if rec.bot_id != bot_id || rec.request.find(option).is_none() {
        return Ok(Claim::Unknown);
    }
    if rec.msg.sender_open_id != operator_open_id {
        return Ok(Claim::NotOwner);
    }
    if rec.picked.is_some() {
        return Ok(Claim::Already(Box::new(rec)));
    }
    if now_ms - rec.created_ms > EXPIRE_MS {
        return Ok(Claim::Expired);
    }
    rec.picked = Some(option.to_string());
    rec.write(&path)?;
    Ok(Claim::Picked(Box::new(rec)))
}

/// 读一条记录（过期提示要用标题刷新卡片）。
pub fn get(id: &str) -> Option<ChoiceRecord> {
    serde_json::from_slice(&std::fs::read(file(id)?).ok()?).ok()
}

/// 清理旧记录。
pub fn purge() {
    crate::materials::remove_older(&dir(), KEEP);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::test_home;

    pub(crate) fn request(n: usize) -> ChoiceRequest {
        let o = |i: usize| ChoiceOption { id: format!("s{i}"), name: format!("风格{i}"), desc: "说明".into(), image: None, prompt: format!("用风格{i}做"), image_key: Some(format!("img_{i}")) };
        ChoiceRequest { title: "选一个视频风格".into(), note: "示例产品 1.0".into(), options: (1..=n).map(o).collect(), fallback: Some(ChoiceOption { id: "any".into(), name: "你帮我选".into(), desc: String::new(), image: None, prompt: "风格你来定，直接做".into(), image_key: None }) }
    }

    fn record(n: usize) -> ChoiceRecord {
        let msg = IncomingMessage { message_id: "om_1".into(), chat_id: "oc_1".into(), sender_open_id: "ou_a".into(), text: "做个视频".into(), is_group: true, ..Default::default() };
        ChoiceRecord::new("b1", msg, Engine::Claude, Some("s1".into()), request(n), Materials::default(), 1_000)
    }

    fn walk<'a>(v: &'a Value, out: &mut Vec<&'a Value>) {
        match v {
            Value::Object(m) => {
                out.push(v);
                m.values().for_each(|x| walk(x, out));
            }
            Value::Array(a) => a.iter().for_each(|x| walk(x, out)),
            _ => {}
        }
    }

    fn taps(card: &Value) -> Vec<Value> {
        let mut all = Vec::new();
        walk(card, &mut all);
        all.into_iter().filter_map(|n| n.get("behaviors")).map(|b| b[0]["value"].clone()).collect()
    }

    #[test]
    fn waiting_card_makes_every_option_one_tap() {
        let r = record(3);
        let card = r.card(CardState::Waiting);
        let want: Vec<Value> = ["s1", "s2", "s3", "any"].iter().map(|o| json!({ "choice": r.id, "option": o })).collect();
        assert_eq!(taps(&card), want, "按钮里只有两个编号");
        let text = card.to_string();
        for i in 1..=3 {
            assert!(text.contains(&format!("img_{i}")) && text.contains(&format!("风格{i}")));
        }
        assert!(card.get("header").is_none(), "不用彩色标题栏");
    }

    #[test]
    fn picked_and_expired_cards_cannot_be_tapped() {
        let mut r = record(2);
        r.picked = Some("s2".into());
        let c = r.card(CardState::Picked { ahead: None });
        assert!(taps(&c).is_empty());
        let t = c.to_string();
        assert!(t.contains("已选「风格2」，开始制作") && t.contains("img_2") && !t.contains("img_1"));
        assert!(r.card(CardState::Picked { ahead: Some(2) }).to_string().contains("前面还有 2 个任务，排队中"));
        assert!(taps(&r.card(CardState::Expired)).is_empty());
        assert!(r.picked_note().contains("用风格2做") && r.picked_note().contains("不要再问"));
    }

    #[test]
    fn only_first_click_by_owner_wins_and_survives_restart() {
        let _h = test_home();
        let r = record(2);
        r.save().unwrap();
        assert_eq!(claim(&r.id, "s1", "b1", "ou_other", 2_000).unwrap(), Claim::NotOwner);
        assert_eq!(claim(&r.id, "nope", "b1", "ou_a", 2_000).unwrap(), Claim::Unknown);
        assert_eq!(claim(&r.id, "s1", "b2", "ou_a", 2_000).unwrap(), Claim::Unknown, "别的机器人不能点");
        // 记录只在磁盘上，claim 不依赖内存状态，等于重启后也能点
        let Claim::Picked(p) = claim(&r.id, "s1", "b1", "ou_a", 2_000).unwrap() else { panic!("第一次点击应生效") };
        assert_eq!((p.picked.as_deref(), &p.msg), (Some("s1"), &r.msg));
        let Claim::Already(a) = claim(&r.id, "s2", "b1", "ou_a", 2_001).unwrap() else { panic!("第二次不再生效") };
        assert_eq!(a.picked.as_deref(), Some("s1"), "保留第一次的选择");
    }

    #[test]
    fn concurrent_clicks_run_once() {
        let h = test_home();
        let r = record(2);
        r.save().unwrap();
        let hits = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| {
                    if matches!(claim(&r.id, "s1", "b1", "ou_a", 2_000), Ok(Claim::Picked(_))) {
                        hits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    }
                });
            }
        });
        assert_eq!(hits.into_inner(), 1);
        drop(h);
    }

    #[test]
    fn expires_and_rejects_bad_ids() {
        let _h = test_home();
        let r = record(2);
        r.save().unwrap();
        assert_eq!(claim(&r.id, "s1", "b1", "ou_a", 1_000 + EXPIRE_MS + 1).unwrap(), Claim::Expired);
        for bad in ["", "../config", "a/b", "a\\b"] {
            assert_eq!(claim(bad, "s1", "b1", "ou_a", 1).unwrap(), Claim::Unknown);
        }
    }

    #[test]
    fn load_checks_format() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("c.json");
        assert_eq!(ChoiceRequest::load(&p), Ok(None));
        // skill 实际写出的格式
        std::fs::write(&p, r#"{"title":"选一个视频风格","note":"示例产品 <at id=all></at>","options":[{"id":"a","name":"**甲**","desc":"d","image":"C:/x.jpg","prompt":"p"},{"id":"b","name":"乙","desc":"","image":"C:/y.jpg","prompt":"q"}],"fallback":{"id":"any","name":"你帮我选","prompt":"你来定"}}"#).unwrap();
        let r = ChoiceRequest::load(&p).unwrap().unwrap();
        assert_eq!((r.options[0].name.as_str(), r.options[0].image.as_deref()), ("甲", Some("C:/x.jpg")));
        assert!(!r.note.contains('<'), "不能借说明 @ 所有人");
        for bad in ["{", r#"{"title":"t","options":[{"id":"a","name":"x"}]}"#, r#"{"title":"t","options":[{"id":"a","name":"x"},{"id":"a","name":"y"}]}"#] {
            std::fs::write(&p, bad).unwrap();
            assert!(ChoiceRequest::load(&p).is_err(), "{bad}");
        }
    }

    #[test]
    fn fallback_text_lists_everything() {
        let t = record(2).fallback_text();
        assert!(t.contains("1. 风格1：说明\n2. 风格2：说明") && t.contains("也可以回「你帮我选」"));
    }
}

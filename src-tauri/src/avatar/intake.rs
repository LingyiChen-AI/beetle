//! 收消息：相关性过滤、同一人连发合并、主人是否已回复。

use std::collections::HashMap;

use crate::store::avatar_config::AvatarConfig;

/// 安静多久（毫秒）才把一批连发消息交给 AI。
pub const QUIET_MS: i64 = 20_000;

#[derive(Debug, Clone, PartialEq)]
pub struct RawMsg {
    pub msg_id: String,
    pub chat_id: String,
    pub chat_name: String,
    /// "p2p" / "group"
    pub chat_type: String,
    pub sender_union_id: String,
    pub sender_name: String,
    pub text: String,
    pub create_ms: i64,
    pub parent_id: Option<String>,
    pub mention_union_ids: Vec<String>,
    pub mentions_avatar_bot: bool,
    pub sender_is_bot: bool,
}

/// 这条消息要不要处理。Err 里是原因 key。
pub fn relevant(
    m: &RawMsg,
    owner_union: &str,
    cfg: &AvatarConfig,
    parent_sender_union: Option<&str>,
) -> Result<(), &'static str> {
    // 主人身份未知时什么都不处理
    if owner_union.is_empty() {
        return Err("not_for_owner");
    }
    if !m.sender_union_id.is_empty() && m.sender_union_id == owner_union {
        return Err("self");
    }
    if m.sender_is_bot {
        return Err("bot");
    }
    if cfg.ignore_users.iter().any(|u| u.union_id == m.sender_union_id) {
        return Err("ignored_user");
    }
    if m.chat_type == "p2p" {
        return if cfg.watch_p2p { Ok(()) } else { Err("p2p_off") };
    }
    // 没选群 = 所有群里 @我 的都处理；选了群就只处理这些群
    if !cfg.groups.is_empty() && !cfg.groups.iter().any(|g| g.chat_id == m.chat_id) {
        return Err("group_not_watched");
    }
    // 关了「群里 @我 / 回复我」就不处理任何群消息
    if !cfg.watch_at_me {
        return Err("at_off");
    }
    let at_owner = m.mention_union_ids.iter().any(|u| u == owner_union);
    let reply_owner = parent_sender_union == Some(owner_union);
    if at_owner || reply_owner {
        Ok(())
    } else {
        Err("not_for_owner")
    }
}

/// 同一会话同一发送人的连发合并器。
#[derive(Debug, Default)]
pub struct Debouncer {
    pub pending: HashMap<(String, String), Vec<RawMsg>>,
}

impl Debouncer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, m: RawMsg) {
        self.pending
            .entry((m.chat_id.clone(), m.sender_union_id.clone()))
            .or_default()
            .push(m);
    }

    /// 取出已安静够久的批次；组内按时间排序。
    pub fn drain_ready(&mut self, now_ms: i64, quiet_ms: i64) -> Vec<Vec<RawMsg>> {
        let ready: Vec<(String, String)> = self
            .pending
            .iter()
            .filter(|(_, v)| v.iter().map(|m| m.create_ms).max().map_or(false, |t| now_ms - t >= quiet_ms))
            .map(|(k, _)| k.clone())
            .collect();
        let mut out: Vec<Vec<RawMsg>> = Vec::new();
        for k in ready {
            if let Some(mut v) = self.pending.remove(&k) {
                v.sort_by_key(|m| m.create_ms);
                out.push(v);
            }
        }
        out.sort_by_key(|v| v.first().map_or(0, |m| m.create_ms));
        out
    }
}

/// 主人是否已经回复过这批消息（`later` 是批次之后的消息）。
/// 私聊里主人在批次之后说过话就算；群里只认「回复了批次里任一条」或「@了提问人」。
pub fn owner_replied_after(owner_union: &str, chat_type: &str, batch: &[RawMsg], later: &[RawMsg]) -> bool {
    if owner_union.is_empty() {
        return false;
    }
    let last_ms = batch.iter().map(|m| m.create_ms).max().unwrap_or(i64::MIN);
    let mut from_owner = later
        .iter()
        .filter(|m| m.sender_union_id == owner_union && m.create_ms > last_ms);
    if chat_type == "p2p" {
        return from_owner.next().is_some();
    }
    from_owner.any(|m| {
        let reply_batch = m
            .parent_id
            .as_deref()
            .map_or(false, |p| batch.iter().any(|b| b.msg_id == p));
        let at_asker = m
            .mention_union_ids
            .iter()
            .any(|u| !u.is_empty() && batch.iter().any(|b| &b.sender_union_id == u));
        reply_batch || at_asker
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::avatar_config::{AvatarGroup, AvatarUser};
    use crate::store::config::Bot;

    fn msg(id: &str, sender: &str, t: i64) -> RawMsg {
        RawMsg {
            msg_id: id.into(),
            chat_id: "oc_1".into(),
            chat_name: "群".into(),
            chat_type: "group".into(),
            sender_union_id: sender.into(),
            sender_name: "某人".into(),
            text: "hi".into(),
            create_ms: t,
            parent_id: None,
            mention_union_ids: vec![],
            mentions_avatar_bot: false,
            sender_is_bot: false,
        }
    }

    fn cfg() -> AvatarConfig {
        let mut c = AvatarConfig::new(Bot::new_default("avatar", "x", "cli_x"), "s".into());
        c.groups = vec![AvatarGroup { chat_id: "oc_1".into(), name: "群".into() }];
        c
    }

    #[test]
    fn debounce_merges_burst() {
        let mut d = Debouncer::default();
        d.push(msg("m1", "u1", 0));
        d.push(msg("m2", "u1", 5_000));
        d.push(msg("m3", "u1", 12_000));
        assert!(d.drain_ready(25_000, QUIET_MS).is_empty());
        let out = d.drain_ready(32_000, QUIET_MS);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].len(), 3);
        assert_eq!(out[0][0].msg_id, "m1");
    }

    #[test]
    fn relevant_group_requires_mention_or_reply() {
        let c = cfg();
        let mut m = msg("m1", "u1", 0);
        assert_eq!(relevant(&m, "owner", &c, None), Err("not_for_owner"));
        m.mentions_avatar_bot = true;
        assert_eq!(relevant(&m, "owner", &c, None), Err("not_for_owner"));
        m.mention_union_ids = vec!["owner".into()];
        assert_eq!(relevant(&m, "owner", &c, None), Ok(()));
        let m2 = msg("m2", "u1", 0);
        assert_eq!(relevant(&m2, "owner", &c, Some("owner")), Ok(()));
    }

    #[test]
    fn empty_owner_is_safe() {
        let c = cfg();
        let mut m = msg("m1", "", 0);
        m.mention_union_ids = vec!["".into()];
        assert_eq!(relevant(&m, "", &c, None), Err("not_for_owner"));
        // 发送人为空不判成 self
        assert_eq!(relevant(&m, "owner", &c, None), Err("not_for_owner"));
        let batch = vec![msg("m1", "u1", 0)];
        assert!(!owner_replied_after("", "p2p", &batch, &[msg("o", "", 10)]));
        assert!(!owner_replied_after("", "group", &batch, &[msg("o", "", 10)]));
    }

    #[test]
    fn relevant_ignored_user() {
        let mut c = cfg();
        c.ignore_users = vec![AvatarUser { union_id: "u1".into(), name: "x".into() }];
        let m = msg("m1", "u1", 0);
        assert_eq!(relevant(&m, "owner", &c, None), Err("ignored_user"));
    }

    #[test]
    fn relevant_misc_reasons() {
        let mut c = cfg();
        assert_eq!(relevant(&msg("m", "owner", 0), "owner", &c, None), Err("self"));
        let mut b = msg("m", "u1", 0);
        b.sender_is_bot = true;
        assert_eq!(relevant(&b, "owner", &c, None), Err("bot"));
        let mut other = msg("m", "u1", 0);
        other.chat_id = "oc_other".into();
        assert_eq!(relevant(&other, "owner", &c, None), Err("group_not_watched"));
        let mut p = msg("m", "u1", 0);
        p.chat_type = "p2p".into();
        assert_eq!(relevant(&p, "owner", &c, None), Ok(()));
        c.watch_p2p = false;
        assert_eq!(relevant(&p, "owner", &c, None), Err("p2p_off"));
    }

    #[test]
    fn relevant_at_me_off_skips_group() {
        let mut c = cfg();
        c.watch_at_me = false;
        let mut m = msg("m1", "u1", 0);
        m.mention_union_ids = vec!["owner".into()];
        assert_eq!(relevant(&m, "owner", &c, None), Err("at_off"));
        assert_eq!(relevant(&msg("m2", "u1", 0), "owner", &c, Some("owner")), Err("at_off"));
        // 私聊不受影响
        let mut p = msg("m3", "u1", 0);
        p.chat_type = "p2p".into();
        assert_eq!(relevant(&p, "owner", &c, None), Ok(()));
    }

    #[test]
    fn owner_replied_group_only_counts_reply_or_mention() {
        let batch = vec![msg("m1", "u1", 0), msg("m2", "u1", 500)];
        let unrelated = msg("o1", "owner", 1_000);
        assert!(!owner_replied_after("owner", "group", &batch, &[unrelated]));
        let mut reply = msg("o2", "owner", 2_000);
        reply.parent_id = Some("m2".into());
        assert!(owner_replied_after("owner", "group", &batch, &[reply]));
        // 回复本批第一条也算
        let mut reply_first = msg("o5", "owner", 2_000);
        reply_first.parent_id = Some("m1".into());
        assert!(owner_replied_after("owner", "group", &batch, &[reply_first]));
        let mut at = msg("o3", "owner", 3_000);
        at.mention_union_ids = vec!["u1".into()];
        assert!(owner_replied_after("owner", "group", &batch, &[at]));
        assert!(owner_replied_after("owner", "p2p", &batch, &[msg("o4", "owner", 1_000)]));
        // 早于批次最后一条的不算
        assert!(!owner_replied_after("owner", "p2p", &batch, &[msg("o6", "owner", 100)]));
    }
}

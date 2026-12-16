//! 分身事项存储（avatar.db）：每条被分身处理的消息一条事项，附消息去重表和各会话的拉取游标。

use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};

const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// 事项状态
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ItemStatus {
    /// 处理中
    #[default]
    Processing,
    /// 待确认
    Pending,
    /// 自动发送
    AutoSent,
    /// 确认后发送
    Sent,
    /// 已忽略
    Ignored,
    /// 本人已回复
    SelfReplied,
    /// 处理失败
    Failed,
    /// 发送失败
    SendError,
}

impl ItemStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            ItemStatus::Processing => "processing",
            ItemStatus::Pending => "pending",
            ItemStatus::AutoSent => "auto_sent",
            ItemStatus::Sent => "sent",
            ItemStatus::Ignored => "ignored",
            ItemStatus::SelfReplied => "self_replied",
            ItemStatus::Failed => "failed",
            ItemStatus::SendError => "send_error",
        }
    }

    pub fn parse(s: &str) -> Result<ItemStatus, String> {
        Ok(match s {
            "processing" => ItemStatus::Processing,
            "pending" => ItemStatus::Pending,
            "auto_sent" => ItemStatus::AutoSent,
            "sent" => ItemStatus::Sent,
            "ignored" => ItemStatus::Ignored,
            "self_replied" => ItemStatus::SelfReplied,
            "failed" => ItemStatus::Failed,
            "send_error" => ItemStatus::SendError,
            other => return Err(format!("未知的事项状态：{other}")),
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AvatarItem {
    pub id: String,
    pub run_id: Option<String>,
    pub chat_id: String,
    pub chat_name: String,
    /// p2p | group
    pub chat_type: String,
    pub sender_union_id: String,
    pub sender_name: String,
    pub msg_text: String,
    /// 消息到达时间（毫秒）
    pub received_at: i64,
    pub category: Option<String>,
    pub confidence: Option<f32>,
    pub conclusion: String,
    pub draft: String,
    pub final_text: String,
    pub edited: bool,
    pub status: ItemStatus,
    pub reason: String,
    pub sent_msg_id: Option<String>,
    pub decided_at: Option<i64>,
    pub created_at: i64,
    pub writes: Vec<String>,
    /// 群里回复用的根消息 id
    pub root_msg_id: String,
    /// 和 PR 有关的自动化（请你合并 PR 时），消息里每个 PR 一条；存在 `pr_action` 列
    #[serde(default)]
    pub pr_actions: Vec<PrAction>,
}

/// `pr_action` 列：JSON 数组；没有 PR 时存 NULL。
fn pr_actions_json(actions: &[PrAction]) -> Option<String> {
    if actions.is_empty() { None } else { serde_json::to_string(actions).ok() }
}

/// 读 `pr_action` 列：新数据是数组，老数据是单个对象。
fn parse_pr_actions(text: Option<&str>) -> Vec<PrAction> {
    let Some(t) = text.filter(|t| !t.trim().is_empty()) else { return Vec::new() };
    serde_json::from_str::<Vec<PrAction>>(t)
        .or_else(|_| serde_json::from_str::<PrAction>(t).map(|a| vec![a]))
        .unwrap_or_default()
}

/// 一条事项上挂的 PR 自动化。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PrAction {
    /// PR 规范链接
    pub url: String,
    /// 界面上显示的名字，如 `demo-service !84`
    pub label: String,
    /// 审查时（也是要合并的）PR 最新提交
    #[serde(default)]
    pub head_sha: String,
    /// merge：审查准入、等你点合并 / merged：已合并 / ask_review：回复对方先提审 / blocked：审查没过
    pub kind: String,
    /// 给主人看的一句说明（审查情况、合并失败原因等）
    #[serde(default)]
    pub note: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AvatarStats {
    pub pending: u32,
    pub oldest_pending_ms: Option<i64>,
    pub auto_sent_today: u32,
    pub auto_by_category: Vec<(String, u32)>,
    pub done_today: u32,
    pub sent_after_confirm_today: u32,
    pub ignored_today: u32,
    pub avg_process_ms: Option<i64>,
    pub edited_today: u32,
}

pub struct AvatarStore {
    conn: Mutex<Connection>,
}

fn db_err(e: rusqlite::Error) -> String {
    format!("分身事项库操作失败：{e}")
}

const COLS: &str = "id, run_id, chat_id, chat_name, chat_type, sender_union_id, sender_name, \
    msg_text, received_at, category, confidence, conclusion, draft, final_text, edited, status, \
    reason, sent_msg_id, decided_at, created_at, writes, root_msg_id, pr_action";

fn conv_err(idx: usize, msg: String) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(
        idx,
        rusqlite::types::Type::Text,
        Box::<dyn std::error::Error + Send + Sync>::from(msg),
    )
}

fn row_to_item(row: &Row) -> rusqlite::Result<AvatarItem> {
    let status: String = row.get(15)?;
    let writes: String = row.get(20)?;
    let confidence: Option<f64> = row.get(10)?;
    Ok(AvatarItem {
        id: row.get(0)?,
        run_id: row.get(1)?,
        chat_id: row.get(2)?,
        chat_name: row.get(3)?,
        chat_type: row.get(4)?,
        sender_union_id: row.get(5)?,
        sender_name: row.get(6)?,
        msg_text: row.get(7)?,
        received_at: row.get(8)?,
        category: row.get(9)?,
        confidence: confidence.map(|c| c as f32),
        conclusion: row.get(11)?,
        draft: row.get(12)?,
        final_text: row.get(13)?,
        edited: row.get::<_, i64>(14)? != 0,
        status: ItemStatus::parse(&status).map_err(|m| conv_err(15, m))?,
        reason: row.get(16)?,
        sent_msg_id: row.get(17)?,
        decided_at: row.get(18)?,
        created_at: row.get(19)?,
        writes: serde_json::from_str(&writes).unwrap_or_default(),
        root_msg_id: row.get(21)?,
        pr_actions: parse_pr_actions(row.get::<_, Option<String>>(22)?.as_deref()),
    })
}

impl AvatarStore {
    pub fn open(path: impl AsRef<Path>) -> Result<AvatarStore, String> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("创建分身事项库目录失败：{e}"))?;
        }
        let conn = Connection::open(path).map_err(db_err)?;
        // journal_mode 会返回一行结果，必须用 query_row 读掉
        conn.query_row("PRAGMA journal_mode=WAL", [], |r| r.get::<_, String>(0))
            .map_err(db_err)?;
        conn.busy_timeout(BUSY_TIMEOUT).map_err(db_err)?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS avatar_items (
                id TEXT PRIMARY KEY,
                run_id TEXT,
                chat_id TEXT NOT NULL,
                chat_name TEXT NOT NULL,
                chat_type TEXT NOT NULL,
                sender_union_id TEXT NOT NULL,
                sender_name TEXT NOT NULL,
                msg_text TEXT NOT NULL,
                received_at INTEGER NOT NULL,
                category TEXT,
                confidence REAL,
                conclusion TEXT NOT NULL,
                draft TEXT NOT NULL,
                final_text TEXT NOT NULL,
                edited INTEGER NOT NULL DEFAULT 0,
                status TEXT NOT NULL,
                reason TEXT NOT NULL,
                sent_msg_id TEXT,
                decided_at INTEGER,
                created_at INTEGER NOT NULL,
                writes TEXT NOT NULL DEFAULT '[]',
                root_msg_id TEXT NOT NULL,
                pr_action TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_avatar_items_status ON avatar_items(status, created_at DESC);
            CREATE INDEX IF NOT EXISTS idx_avatar_items_chat ON avatar_items(chat_id, status);
            CREATE INDEX IF NOT EXISTS idx_avatar_items_sent ON avatar_items(sent_msg_id);
            CREATE TABLE IF NOT EXISTS avatar_item_msgs (
                msg_id TEXT PRIMARY KEY,
                item_id TEXT NOT NULL,
                sent_at INTEGER NOT NULL DEFAULT 0
            );
            CREATE INDEX IF NOT EXISTS idx_avatar_item_msgs_item ON avatar_item_msgs(item_id);
            CREATE TABLE IF NOT EXISTS avatar_cursors (
                chat_id TEXT PRIMARY KEY,
                last_ts INTEGER NOT NULL
            );",
        )
        .map_err(db_err)?;
        // 老库补列：pr_action（PR 自动化）
        let has_pr: bool = conn
            .prepare("SELECT 1 FROM pragma_table_info('avatar_items') WHERE name = 'pr_action'")
            .and_then(|mut st| st.exists([]))
            .map_err(db_err)?;
        if !has_pr {
            conn.execute_batch("ALTER TABLE avatar_items ADD COLUMN pr_action TEXT").map_err(db_err)?;
        }
        Ok(AvatarStore { conn: Mutex::new(conn) })
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Connection>, String> {
        self.conn.lock().map_err(|_| "分身事项库被占用（锁中毒）".to_string())
    }

    /// 插入事项并登记它包含的消息 id。任一 msg_id 已存在时什么都不写，返回 false。
    pub fn insert_item(&self, item: &AvatarItem, msg_ids: &[String]) -> Result<bool, String> {
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(db_err)?;
        for m in msg_ids {
            let exists: Option<i64> = tx
                .query_row("SELECT 1 FROM avatar_item_msgs WHERE msg_id = ?1", [m], |r| r.get(0))
                .optional()
                .map_err(db_err)?;
            if exists.is_some() {
                return Ok(false); // tx 丢弃时自动回滚
            }
        }
        tx.execute(
            &format!(
                "INSERT INTO avatar_items ({COLS}) VALUES \
                 (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23)"
            ),
            params![
                item.id,
                item.run_id,
                item.chat_id,
                item.chat_name,
                item.chat_type,
                item.sender_union_id,
                item.sender_name,
                item.msg_text,
                item.received_at,
                item.category,
                item.confidence.map(|c| c as f64),
                item.conclusion,
                item.draft,
                item.final_text,
                item.edited as i64,
                item.status.as_str(),
                item.reason,
                item.sent_msg_id,
                item.decided_at,
                item.created_at,
                serde_json::to_string(&item.writes).unwrap_or_else(|_| "[]".into()),
                item.root_msg_id,
                pr_actions_json(&item.pr_actions),
            ],
        )
        .map_err(db_err)?;
        for m in msg_ids {
            tx.execute(
                "INSERT INTO avatar_item_msgs (msg_id, item_id, sent_at) VALUES (?1, ?2, ?3)",
                params![m, item.id, item.received_at],
            )
            .map_err(db_err)?;
        }
        tx.commit().map_err(db_err)?;
        Ok(true)
    }

    pub fn update_item(&self, item: &AvatarItem) -> Result<(), String> {
        let conn = self.lock()?;
        conn.execute(
            "UPDATE avatar_items SET run_id=?2, chat_id=?3, chat_name=?4, chat_type=?5, \
             sender_union_id=?6, sender_name=?7, msg_text=?8, received_at=?9, category=?10, \
             confidence=?11, conclusion=?12, draft=?13, final_text=?14, edited=?15, status=?16, \
             reason=?17, sent_msg_id=?18, decided_at=?19, created_at=?20, writes=?21, \
             root_msg_id=?22, pr_action=?23 WHERE id=?1",
            params![
                item.id,
                item.run_id,
                item.chat_id,
                item.chat_name,
                item.chat_type,
                item.sender_union_id,
                item.sender_name,
                item.msg_text,
                item.received_at,
                item.category,
                item.confidence.map(|c| c as f64),
                item.conclusion,
                item.draft,
                item.final_text,
                item.edited as i64,
                item.status.as_str(),
                item.reason,
                item.sent_msg_id,
                item.decided_at,
                item.created_at,
                serde_json::to_string(&item.writes).unwrap_or_else(|_| "[]".into()),
                item.root_msg_id,
                pr_actions_json(&item.pr_actions),
            ],
        )
        .map_err(db_err)?;
        Ok(())
    }

    pub fn get_item(&self, id: &str) -> Result<Option<AvatarItem>, String> {
        let conn = self.lock()?;
        conn.query_row(
            &format!("SELECT {COLS} FROM avatar_items WHERE id = ?1"),
            [id],
            row_to_item,
        )
        .optional()
        .map_err(db_err)
    }

    /// tab：pending | running | done | ignored。按创建时间倒序，`before` 为创建时间上界（不含）。
    pub fn list(&self, tab: &str, limit: u32, before: Option<i64>) -> Result<Vec<AvatarItem>, String> {
        let cond = match tab {
            "pending" => "status = 'pending'",
            "running" => "status = 'processing'",
            "done" => "status IN ('auto_sent','sent','self_replied','send_error','failed')",
            "ignored" => "status = 'ignored'",
            other => return Err(format!("未知的事项分栏：{other}")),
        };
        let conn = self.lock()?;
        let sql = format!(
            "SELECT {COLS} FROM avatar_items WHERE {cond} AND created_at < ?1 \
             ORDER BY created_at DESC, id DESC LIMIT ?2"
        );
        let mut stmt = conn.prepare(&sql).map_err(db_err)?;
        let rows = stmt
            .query_map(params![before.unwrap_or(i64::MAX), limit as i64], row_to_item)
            .map_err(db_err)?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(db_err)
    }

    /// 某会话所有待确认事项，按创建时间从旧到新。
    pub fn pending_for_chat(&self, chat_id: &str) -> Result<Vec<AvatarItem>, String> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(&format!(
                "SELECT {COLS} FROM avatar_items WHERE chat_id = ?1 AND status = 'pending' \
                 ORDER BY created_at ASC, id ASC"
            ))
            .map_err(db_err)?;
        let rows = stmt.query_map([chat_id], row_to_item).map_err(db_err)?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(db_err)
    }

    pub fn cursor(&self, chat_id: &str) -> Result<Option<i64>, String> {
        let conn = self.lock()?;
        conn.query_row("SELECT last_ts FROM avatar_cursors WHERE chat_id = ?1", [chat_id], |r| r.get(0))
            .optional()
            .map_err(db_err)
    }

    pub fn set_cursor(&self, chat_id: &str, ts: i64) -> Result<(), String> {
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO avatar_cursors (chat_id, last_ts) VALUES (?1, ?2) \
             ON CONFLICT(chat_id) DO UPDATE SET last_ts = excluded.last_ts",
            params![chat_id, ts],
        )
        .map_err(db_err)?;
        Ok(())
    }

    /// 某会话 `since_ms` 以来自动发送的条数（用于限频）。
    pub fn recent_auto_sent(&self, chat_id: &str, since_ms: i64) -> Result<u32, String> {
        let conn = self.lock()?;
        let n: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM avatar_items WHERE chat_id = ?1 AND status = 'auto_sent' \
                 AND COALESCE(decided_at, created_at) >= ?2",
                params![chat_id, since_ms],
                |r| r.get(0),
            )
            .map_err(db_err)?;
        Ok(n as u32)
    }

    /// 统计；“今天”= 决定时间（没有则创建时间）不早于 `day_start_ms`。
    pub fn stats(&self, day_start_ms: i64) -> Result<AvatarStats, String> {
        let conn = self.lock()?;
        let (pending, oldest): (i64, Option<i64>) = conn
            .query_row(
                "SELECT COUNT(*), MIN(created_at) FROM avatar_items WHERE status = 'pending'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(db_err)?;
        let day = "COALESCE(decided_at, created_at) >= ?1";
        let count = |extra: &str| -> Result<u32, String> {
            let n: i64 = conn
                .query_row(
                    &format!("SELECT COUNT(*) FROM avatar_items WHERE {day} AND {extra}"),
                    [day_start_ms],
                    |r| r.get(0),
                )
                .map_err(db_err)?;
            Ok(n as u32)
        };
        let auto_sent_today = count("status = 'auto_sent'")?;
        let done_today = count("status IN ('auto_sent','sent','self_replied','send_error','failed')")?;
        let sent_after_confirm_today = count("status = 'sent'")?;
        let ignored_today = count("status = 'ignored'")?;
        let edited_today = count("edited = 1")?;

        let mut stmt = conn
            .prepare(&format!(
                "SELECT COALESCE(category, ''), COUNT(*) AS n FROM avatar_items \
                 WHERE {day} AND status = 'auto_sent' GROUP BY 1 ORDER BY n DESC, 1 ASC"
            ))
            .map_err(db_err)?;
        let auto_by_category = stmt
            .query_map([day_start_ms], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as u32)))
            .map_err(db_err)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(db_err)?;

        let avg: Option<f64> = conn
            .query_row(
                "SELECT AVG(decided_at - received_at) FROM avatar_items \
                 WHERE decided_at IS NOT NULL AND decided_at >= ?1 \
                 AND status NOT IN ('processing','pending')",
                [day_start_ms],
                |r| r.get(0),
            )
            .map_err(db_err)?;

        Ok(AvatarStats {
            pending: pending as u32,
            oldest_pending_ms: oldest,
            auto_sent_today,
            auto_by_category,
            done_today,
            sent_after_confirm_today,
            ignored_today,
            avg_process_ms: avg.map(|a| a.round() as i64),
            edited_today,
        })
    }

    /// 清理 `days` 天前创建、且已经有结论（非处理中 / 待确认）的事项及其消息登记；游标不动。
    pub fn purge_older_than(&self, days: u32) -> Result<u32, String> {
        let cutoff = chrono::Utc::now().timestamp_millis() - days as i64 * 86_400_000;
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(db_err)?;
        let cond = "created_at < ?1 AND status NOT IN ('processing','pending')";
        tx.execute(
            &format!("DELETE FROM avatar_item_msgs WHERE item_id IN (SELECT id FROM avatar_items WHERE {cond})"),
            [cutoff],
        )
        .map_err(db_err)?;
        let n = tx
            .execute(&format!("DELETE FROM avatar_items WHERE {cond}"), [cutoff])
            .map_err(db_err)?;
        tx.commit().map_err(db_err)?;
        Ok(n as u32)
    }

    /// 这条消息是不是分身发出的（某个事项的 sent_msg_id）。
    pub fn is_sent_msg_id(&self, msg_id: &str) -> Result<bool, String> {
        let conn = self.lock()?;
        let hit: Option<i64> = conn
            .query_row("SELECT 1 FROM avatar_items WHERE sent_msg_id = ?1 LIMIT 1", [msg_id], |r| r.get(0))
            .optional()
            .map_err(db_err)?;
        Ok(hit.is_some())
    }

    /// 事项包含的全部消息 id。
    pub fn msg_ids_of(&self, item_id: &str) -> Result<Vec<String>, String> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare("SELECT msg_id FROM avatar_item_msgs WHERE item_id = ?1 ORDER BY sent_at ASC, msg_id ASC")
            .map_err(db_err)?;
        let rows = stmt.query_map([item_id], |r| r.get::<_, String>(0)).map_err(db_err)?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(db_err)
    }

    /// 把所有「处理中」的事项标成处理失败（启动时清理上次退出遗留的），返回条数。
    pub fn fail_processing(&self, reason: &str, now_ms: i64) -> Result<u32, String> {
        let conn = self.lock()?;
        let n = conn
            .execute(
                "UPDATE avatar_items SET status = 'failed', reason = ?1, decided_at = ?2 WHERE status = 'processing'",
                params![reason, now_ms],
            )
            .map_err(db_err)?;
        Ok(n as u32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, AvatarStore) {
        let dir = tempfile::tempdir().unwrap();
        let s = AvatarStore::open(dir.path().join("avatar.db")).unwrap();
        (dir, s)
    }

    fn item(id: &str, status: ItemStatus, at: i64) -> AvatarItem {
        AvatarItem {
            id: id.into(),
            chat_id: "oc_1".into(),
            chat_name: "群".into(),
            chat_type: "group".into(),
            status,
            received_at: at,
            created_at: at,
            decided_at: Some(at),
            ..Default::default()
        }
    }

    #[test]
    fn sent_ids_msg_ids_and_fail_processing() {
        let (_d, s) = store();
        let mut a = item("a", ItemStatus::AutoSent, 1000);
        a.sent_msg_id = Some("om_s1".into());
        assert!(s.insert_item(&a, &["m2".to_string(), "m1".to_string()]).unwrap());
        assert!(s.is_sent_msg_id("om_s1").unwrap());
        assert!(!s.is_sent_msg_id("om_other").unwrap());
        let mut ids = s.msg_ids_of("a").unwrap();
        ids.sort();
        assert_eq!(ids, vec!["m1".to_string(), "m2".to_string()]);
        let p = item("p", ItemStatus::Processing, 2000);
        assert!(s.insert_item(&p, &["m3".to_string()]).unwrap());
        assert_eq!(s.fail_processing("客户端退出，处理中断", 3000).unwrap(), 1);
        let p = s.get_item("p").unwrap().unwrap();
        assert_eq!(p.status, ItemStatus::Failed);
        assert_eq!(p.reason, "客户端退出，处理中断");
        assert_eq!(s.get_item("a").unwrap().unwrap().status, ItemStatus::AutoSent);
    }

    #[test]
    fn insert_dedups_by_msg_id() {
        let (_d, s) = store();
        let a = item("a", ItemStatus::Pending, 1000);
        assert!(s.insert_item(&a, &["m1".to_string()]).unwrap());
        let b = item("b", ItemStatus::Pending, 2000);
        assert!(!s.insert_item(&b, &["m0".to_string(), "m1".to_string()]).unwrap());
        assert!(s.get_item("b").unwrap().is_none());
        assert_eq!(s.list("pending", 10, None).unwrap().len(), 1);
    }

    #[test]
    fn tabs_partition_statuses() {
        let (_d, s) = store();
        let all = [
            ItemStatus::Processing,
            ItemStatus::Pending,
            ItemStatus::AutoSent,
            ItemStatus::Sent,
            ItemStatus::Ignored,
            ItemStatus::SelfReplied,
            ItemStatus::Failed,
            ItemStatus::SendError,
        ];
        for (i, st) in all.iter().enumerate() {
            let it = item(&format!("i{i}"), *st, 1000 + i as i64);
            assert!(s.insert_item(&it, &[format!("m{i}")]).unwrap());
        }
        assert_eq!(s.list("pending", 50, None).unwrap().len(), 1);
        assert_eq!(s.list("running", 50, None).unwrap().len(), 1);
        assert_eq!(s.list("done", 50, None).unwrap().len(), 5);
        assert_eq!(s.list("ignored", 50, None).unwrap().len(), 1);
    }

    #[test]
    fn stats_counts_today() {
        let (_d, s) = store();
        let day = 1_000_000;
        let mut a = item("a", ItemStatus::AutoSent, day + 10);
        a.category = Some("prog".into());
        let mut b = item("b", ItemStatus::AutoSent, day + 20);
        b.category = Some("prog".into());
        let mut c = item("c", ItemStatus::Sent, day + 30);
        c.edited = true;
        let mut d = item("d", ItemStatus::AutoSent, day - 500);
        d.category = Some("prog".into());
        for (i, it) in [a, b, c, d].iter().enumerate() {
            assert!(s.insert_item(it, &[format!("m{i}")]).unwrap());
        }
        let st = s.stats(day).unwrap();
        assert_eq!(st.auto_sent_today, 2);
        assert_eq!(st.edited_today, 1);
        assert_eq!(st.auto_by_category, vec![("prog".to_string(), 2)]);
        assert_eq!(st.done_today, 3);
        assert_eq!(st.sent_after_confirm_today, 1);
    }

    #[test]
    fn recent_auto_sent_window() {
        let (_d, s) = store();
        let now = 10_000_000;
        assert!(s.insert_item(&item("a", ItemStatus::AutoSent, now - 10_000), &["m1".into()]).unwrap());
        assert!(s.insert_item(&item("b", ItemStatus::AutoSent, now - 30_000), &["m2".into()]).unwrap());
        assert!(s.insert_item(&item("c", ItemStatus::AutoSent, now - 300_000), &["m3".into()]).unwrap());
        assert_eq!(s.recent_auto_sent("oc_1", now - 60_000).unwrap(), 2);
    }

    #[test]
    fn pr_actions_read_old_single_and_new_list() {
        let a = |n: &str| PrAction { url: format!("u{n}"), label: format!("r !{n}"), kind: "merge".into(), ..Default::default() };
        assert!(parse_pr_actions(None).is_empty());
        let old = serde_json::to_string(&a("1")).unwrap();
        assert_eq!(parse_pr_actions(Some(&old)), vec![a("1")], "老库存的是单个对象");
        let list = vec![a("1"), a("2")];
        assert_eq!(parse_pr_actions(pr_actions_json(&list).as_deref()), list);
        assert_eq!(pr_actions_json(&[]), None);
    }
}

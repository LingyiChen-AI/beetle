//! 飞书多维表格记录：项目页只配「记录哪些字段」，表格由技能脚本 `_shared/bp_bitable.py` 在第一次记录问题时
//! 以机器人主人的身份自动新建（和群的飞书文档一样），建好的表格记在 `<data>/bitable-index/<项目名 hex>.json`。
//! 这里只负责告诉界面「这个项目的表格建好了没有、链接是什么」。

use serde::Serialize;
use std::path::{Path, PathBuf};

pub fn index_dir() -> PathBuf {
    crate::platform::paths::data_dir().join("bitable-index")
}

/// 项目名 → 记录文件名（UTF-8 字节的十六进制，和脚本 `bp_bitable.index_path` 一致，中文项目名也不会撞名）。
pub fn index_file_in(dir: &Path, project: &str) -> PathBuf {
    let hex: String = project.as_bytes().iter().map(|b| format!("{b:02x}")).collect();
    dir.join(format!("{hex}.json"))
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct BitableStatus {
    pub created: bool,
    pub url: String,
    pub table_name: String,
    /// 自动创建的时间（`YYYY-MM-DD HH:MM`）
    pub created_at: String,
}

pub fn status_in(dir: &Path, project: &str) -> BitableStatus {
    let Ok(text) = std::fs::read_to_string(index_file_in(dir, project)) else {
        return BitableStatus::default();
    };
    let v: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
    let s = |k: &str| v[k].as_str().unwrap_or_default().to_string();
    BitableStatus { created: !s("base_token").is_empty(), url: s("url"), table_name: s("name"), created_at: s("created_at") }
}

#[tauri::command]
pub async fn bitable_status(project: String) -> Result<BitableStatus, String> {
    crate::commands::blocking(move || Ok(status_in(&index_dir(), &project))).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_reads_index_written_by_script() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(status_in(dir.path(), "智能工单"), BitableStatus::default());
        assert!(index_file_in(dir.path(), "智能工单").ends_with("e699bae883bde5b7a5e58d95.json"));
        std::fs::write(
            index_file_in(dir.path(), "智能工单"),
            r#"{"base_token":"bas1","table_id":"tbl1","url":"https://x.feishu.cn/base/bas1","name":"智能工单 问题记录","created_at":"2026-12-08 17:30"}"#,
        )
        .unwrap();
        let s = status_in(dir.path(), "智能工单");
        assert!(s.created);
        assert_eq!((s.url.as_str(), s.table_name.as_str()), ("https://x.feishu.cn/base/bas1", "智能工单 问题记录"));
    }
}

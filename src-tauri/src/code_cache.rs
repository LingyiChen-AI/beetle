//! 代码缓存清理：代码审查时每个 PR 检出一个独立 worktree（`<项目>@pr-<编号>`），用完没人删会越积越多。
//! 按「设置 → 运行 → PR 检出目录保留天数」删掉太久没用的，连同项目本体 `.git/worktrees/` 下的登记一起删
//! （等同 `git worktree prune`，不用另起 git 进程）。分支目录（`<项目>@<分支>`）和项目本体不归这里管。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use crate::store::config;

#[derive(Debug, Default, PartialEq)]
pub struct PurgeReport {
    pub removed: Vec<String>,
    pub failed: Vec<String>,
}

/// worktree 的 `.git` 文件里登记的 gitdir（`gitdir: <项目>/.git/worktrees/<名字>`）。不是 worktree 返回 None。
fn worktree_gitdir(dir: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(dir.join(".git")).ok()?;
    let p = PathBuf::from(text.trim().strip_prefix("gitdir:")?.trim());
    Some(if p.is_absolute() { p } else { dir.join(p) })
}

fn mtime(p: &Path) -> Option<SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

/// 最后一次使用时间：目录本身、gitdir 里的 index / HEAD 取最晚的（复审时 git checkout 会改 index 和 HEAD）。
fn last_used(dir: &Path, gitdir: &Path) -> Option<SystemTime> {
    [mtime(dir), mtime(&gitdir.join("index")), mtime(&gitdir.join("HEAD"))].into_iter().flatten().max()
}

/// 删目录；碰到只读文件（git 的 pack 文件常见）先去掉只读再删一遍。
fn remove_tree(p: &Path) -> std::io::Result<()> {
    if std::fs::remove_dir_all(p).is_ok() || !p.exists() {
        return Ok(());
    }
    clear_readonly(p);
    std::fs::remove_dir_all(p)
}

fn clear_readonly(p: &Path) {
    let Ok(entries) = std::fs::read_dir(p) else { return };
    for e in entries.flatten() {
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_dir() {
            clear_readonly(&e.path());
        } else if let Ok(meta) = e.metadata() {
            let mut perm = meta.permissions();
            if perm.readonly() {
                #[allow(clippy::permissions_set_readonly_false)]
                perm.set_readonly(false);
                let _ = std::fs::set_permissions(e.path(), perm);
            }
        }
    }
}

/// 删掉 `root` 下最后一次使用早于 `cutoff` 的 PR 检出目录。
pub fn purge_pr_checkouts(root: &Path, cutoff: SystemTime) -> PurgeReport {
    let mut report = PurgeReport::default();
    let Ok(entries) = std::fs::read_dir(root) else { return report };
    let mut names: Vec<(String, PathBuf)> = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
        .filter(|(name, _)| name.split_once("@pr-").is_some_and(|(proj, n)| !proj.is_empty() && !n.is_empty()))
        .collect();
    names.sort();
    for (name, dir) in names {
        // 只删 worktree（.git 是文件）；别的同名目录不是我们建的，不碰
        let Some(gitdir) = worktree_gitdir(&dir) else { continue };
        if last_used(&dir, &gitdir).is_none_or(|t| t >= cutoff) {
            continue;
        }
        match remove_tree(&dir) {
            Ok(()) => {
                // 登记目录在本缓存里才删（防止 .git 文件指向别处时误删）
                if gitdir.starts_with(root) && gitdir.parent().is_some_and(|p| p.ends_with("worktrees")) {
                    let _ = remove_tree(&gitdir);
                }
                report.removed.push(name);
            }
            Err(e) => report.failed.push(format!("{name}：{e}")),
        }
    }
    report
}

/// 正在清理时再触发（启动 + 保存设置挨得很近）就跳过，避免两个线程删同一批目录。
static RUNNING: AtomicBool = AtomicBool::new(false);

/// 按当前配置（代码缓存目录、保留天数）清一次。
pub fn purge_now() {
    if RUNNING.swap(true, Ordering::AcqRel) {
        return;
    }
    if let Ok(cfg) = config::load() {
        let days = cfg.pr_retention_days();
        let cutoff = SystemTime::now() - Duration::from_secs(days as u64 * 86_400);
        let report = purge_pr_checkouts(&cfg.code_cache_dir(), cutoff);
        if !report.removed.is_empty() {
            eprintln!("beetle: 删除 {} 个超过 {days} 天没用的 PR 检出目录", report.removed.len());
        }
        for f in &report.failed {
            eprintln!("beetle: 删除 PR 检出目录失败：{f}");
        }
    }
    RUNNING.store(false, Ordering::Release);
}

/// 后台清一次（保存设置时调用）。
pub fn purge_in_background() {
    let _ = std::thread::Builder::new().name("pr-checkout-purge".into()).spawn(purge_now);
}

/// 启动时清一次，之后每 24 小时清一次。只在客户端启动时调用一次。
pub fn start_daily_purge() {
    static STARTED: AtomicBool = AtomicBool::new(false);
    // 单测里 Supervisor::new 会被反复调用，各测试的 HOME 不同，不起常驻线程
    if cfg!(test) || STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    let _ = std::thread::Builder::new().name("pr-checkout-purge-daily".into()).spawn(|| loop {
        purge_now();
        std::thread::sleep(Duration::from_secs(86_400));
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::Duration;

    /// 造一个代码缓存：项目本体、两个 PR worktree、一个分支 worktree、一个不是 worktree 的 @pr- 目录。
    fn cache() -> tempfile::TempDir {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        fs::create_dir_all(r.join("proj/.git/worktrees/proj@pr-1")).unwrap();
        fs::write(r.join("proj/.git/worktrees/proj@pr-1/index"), "x").unwrap();
        for name in ["proj@pr-1", "proj@pr-2", "proj@release_V1"] {
            fs::create_dir_all(r.join(name).join("src")).unwrap();
            fs::write(r.join(name).join("src/a.rs"), "fn main() {}").unwrap();
            let gitdir = r.join("proj/.git/worktrees").join(name);
            fs::write(r.join(name).join(".git"), format!("gitdir: {}\n", gitdir.display())).unwrap();
        }
        fs::create_dir_all(r.join("other@pr-9")).unwrap();
        fs::write(r.join("other@pr-9/readme.md"), "not a worktree").unwrap();
        t
    }

    fn future() -> SystemTime {
        SystemTime::now() + Duration::from_secs(3600)
    }

    #[test]
    fn removes_only_pr_worktrees_older_than_cutoff() {
        let t = cache();
        let mut report = purge_pr_checkouts(t.path(), future());
        report.removed.sort();
        assert_eq!(report.removed, ["proj@pr-1", "proj@pr-2"]);
        assert!(report.failed.is_empty(), "{:?}", report.failed);
        assert!(!t.path().join("proj@pr-1").exists());
        assert!(t.path().join("proj").exists(), "项目本体不能删");
        assert!(t.path().join("proj@release_V1").exists(), "分支目录不归这里管");
        assert!(t.path().join("other@pr-9").exists(), "不是 worktree 的不删");
    }

    #[test]
    fn recently_used_kept() {
        let t = cache();
        let past = SystemTime::now() - Duration::from_secs(3600);
        assert_eq!(purge_pr_checkouts(t.path(), past), PurgeReport::default());
        assert!(t.path().join("proj@pr-1").exists());
    }

    #[test]
    fn readonly_files_removed_too() {
        let t = cache();
        let f = t.path().join("proj@pr-2/src/a.rs");
        let mut perm = fs::metadata(&f).unwrap().permissions();
        perm.set_readonly(true);
        fs::set_permissions(&f, perm).unwrap();
        let report = purge_pr_checkouts(t.path(), future());
        assert!(report.failed.is_empty(), "{:?}", report.failed);
        assert!(!t.path().join("proj@pr-2").exists());
    }

    #[test]
    fn missing_root_is_noop() {
        let t = tempfile::tempdir().unwrap();
        assert_eq!(purge_pr_checkouts(&t.path().join("nope"), future()), PurgeReport::default());
    }

    #[test]
    fn last_used_takes_gitdir_index() {
        let t = cache();
        let index = t.path().join("proj/.git/worktrees/proj@pr-1/index");
        let later = SystemTime::now() + Duration::from_secs(7200);
        fs::File::options().write(true).open(&index).unwrap().set_modified(later).unwrap();
        // 目录本身很旧也算刚用过：复审时 git checkout 只改 worktree 里的文件和 gitdir/index
        let report = purge_pr_checkouts(t.path(), future());
        assert_eq!(report.removed, ["proj@pr-2"]);
        assert!(t.path().join("proj@pr-1").exists());
    }
}

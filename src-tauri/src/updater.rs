//! 自动更新：启动后检查一次，之后每 30 分钟检查一次 GitHub Release 上的 `latest.json`（tauri-plugin-updater，更新包有签名校验）。
//! 发现新版本只通知界面（事件 `update-available`），由用户点「立即更新」才下载。
//! 下载完如果还有任务在排队 / 运行，先不装，推 `update-waiting` 告诉界面在等几个任务，等全部跑完再安装并重启；
//! 用户也可以点「立即重启」（`install_update_now`）不等了。

use serde::Serialize;
use std::sync::Mutex;
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager, Runtime};
use tauri_plugin_updater::UpdaterExt;

/// 自动检查间隔。
pub const CHECK_INTERVAL: Duration = Duration::from_secs(30 * 60);
/// 启动后等这么久再做第一次检查（避开启动时的网络和磁盘高峰）。
const FIRST_CHECK_DELAY: Duration = Duration::from_secs(20);
pub const EVENT: &str = "update-available";
/// 下载进度：`{downloaded, total}`（字节；total 可能为 null）。
pub const PROGRESS_EVENT: &str = "update-progress";
/// 已下载、在等任务跑完：`{active}`（还在排队 / 运行的任务数）。
pub const WAITING_EVENT: &str = "update-waiting";
/// 等任务时多久看一次。
const WAIT_POLL: Duration = Duration::from_secs(5);
/// 检查更新连不上时重试几次、每次间隔多久。
const CHECK_ATTEMPTS: usize = 3;
const CHECK_RETRY_DELAY: Duration = Duration::from_secs(5);

/// 检查 / 下载更新用的 updater：带上代理（客户端设置 → 本进程代理环境变量 → Windows 系统代理）。
/// 开机自启时进程里没有代理环境变量，直连 GitHub 又慢又常握手超时（2026-12-03 实测直连 6～13 秒，
/// 界面报「检查更新失败：error sending request」），走系统代理 2 秒左右。
fn updater<R: Runtime>(app: &AppHandle<R>) -> Result<tauri_plugin_updater::Updater, String> {
    let mut b = app.updater_builder();
    let configured = crate::store::config::load().ok().and_then(|c| c.proxy);
    if let Some(url) = crate::platform::sysproxy::agy_proxy(configured).and_then(|p| tauri::Url::parse(&p).ok()) {
        b = b.proxy(url);
    }
    b.build().map_err(|e| e.to_string())
}

/// 检查一次是否有新版本；网络失败隔几秒重试，全部失败返回最后一次的错误。
async fn check_with_retry<R: Runtime>(app: &AppHandle<R>) -> Result<Option<tauri_plugin_updater::Update>, String> {
    let mut last = String::new();
    for attempt in 0..CHECK_ATTEMPTS {
        if attempt > 0 {
            tokio::time::sleep(CHECK_RETRY_DELAY).await;
        }
        match updater(app)?.check().await {
            Ok(u) => return Ok(u),
            Err(e) => last = e.to_string(),
        }
    }
    Err(friendly_error(&last))
}

/// 网络类错误换成看得懂的说明，原文放括号里。
fn friendly_error(e: &str) -> String {
    if e.contains("error sending request") || e.contains("timed out") || e.contains("timeout") {
        format!("连不上 GitHub（{e}），会自动再查；需要代理的话在「设置 › 代理地址」里填")
    } else {
        e.to_string()
    }
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct UpdateStatus {
    pub current: String,
    /// 有新版本时为新版本号。
    pub available: Option<String>,
    pub notes: Option<String>,
    /// 上次检查时间（毫秒时间戳）；还没检查过为 None。
    pub checked_at: Option<i64>,
    /// 上次检查失败的原因（网络不通等），成功时为 None。
    pub error: Option<String>,
}

#[derive(Default)]
pub struct UpdateState(pub Mutex<UpdateStatus>, pub std::sync::atomic::AtomicBool);

impl UpdateState {
    /// 用户点了「立即重启」：不再等任务。
    fn forced(&self) -> bool {
        self.1.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// 还在排队 / 运行的任务数；拿不到运行记录库时按 0 算（不能因此永远不更新）。
fn active_runs<R: Runtime>(app: &AppHandle<R>) -> u64 {
    app.try_state::<crate::commands::AppState>().and_then(|s| s.store.count_active().ok()).unwrap_or(0)
}

/// 下载完后等：没有任务、或用户要求立即重启时返回。每次看到还有任务就把数量推给界面。
pub async fn wait_until_idle(mut active: impl FnMut() -> u64, forced: impl Fn() -> bool, mut notify: impl FnMut(u64), poll: Duration) {
    loop {
        if forced() {
            return;
        }
        let n = active();
        if n == 0 {
            return;
        }
        notify(n);
        tokio::time::sleep(poll).await;
    }
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// 检查一次并更新状态；有新版本时发事件。返回最新状态。
pub async fn check_once<R: Runtime>(app: &AppHandle<R>) -> UpdateStatus {
    let current = app.package_info().version.to_string();
    let result = check_with_retry(app).await;
    let status = match result {
        Ok(Some(u)) => UpdateStatus { current, available: Some(u.version.clone()), notes: u.body.clone(), checked_at: Some(now_ms()), error: None },
        Ok(None) => UpdateStatus { current, available: None, notes: None, checked_at: Some(now_ms()), error: None },
        Err(e) => {
            // 检查失败不清掉已知的新版本，只记原因
            let prev = app.state::<UpdateState>().0.lock().map(|s| s.clone()).unwrap_or_default();
            UpdateStatus { current, checked_at: Some(now_ms()), error: Some(format!("检查更新失败：{e}")), ..prev }
        }
    };
    if let Ok(mut s) = app.state::<UpdateState>().0.lock() {
        *s = status.clone();
    }
    // 先释放锁再发事件
    if status.available.is_some() {
        let _ = app.emit(EVENT, &status);
    }
    status
}

/// 启动后台定时检查（开发版不检查，避免拿 0.x 的开发构建去比线上版本）。
pub fn spawn_periodic<R: Runtime>(app: AppHandle<R>) {
    if cfg!(debug_assertions) {
        return;
    }
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(FIRST_CHECK_DELAY).await;
        loop {
            check_once(&app).await;
            tokio::time::sleep(CHECK_INTERVAL).await;
        }
    });
}

#[tauri::command]
pub async fn update_status(app: AppHandle) -> Result<UpdateStatus, String> {
    let mut s = app.state::<UpdateState>().0.lock().map_err(|e| e.to_string())?.clone();
    s.current = app.package_info().version.to_string();
    Ok(s)
}

#[tauri::command]
pub async fn check_update(app: AppHandle) -> Result<UpdateStatus, String> {
    Ok(check_once(&app).await)
}

/// 下载新版本；有任务在跑就等它们全部结束，再安装并重启客户端。Windows 上安装程序会先结束本进程。
#[tauri::command]
pub async fn install_update(app: AppHandle) -> Result<(), String> {
    let update = check_with_retry(&app)
        .await
        .map_err(|e| format!("检查更新失败：{e}"))?
        .ok_or("已经是最新版本")?;
    // 下载进度推给界面（每多下 1% 左右推一次，避免事件太密）
    let mut downloaded: u64 = 0;
    let mut last_pct: i64 = -1;
    let progress_app = app.clone();
    app.state::<UpdateState>().1.store(false, std::sync::atomic::Ordering::SeqCst);
    let bytes = update
        .download(
            move |chunk, total| {
                downloaded += chunk as u64;
                let pct = total.filter(|t| *t > 0).map(|t| (downloaded * 100 / t) as i64).unwrap_or(-1);
                if pct != last_pct {
                    last_pct = pct;
                    let _ = progress_app.emit(PROGRESS_EVENT, serde_json::json!({ "downloaded": downloaded, "total": total }));
                }
            },
            || {},
        )
        .await
        .map_err(|e| format!("下载更新失败：{e}"))?;
    let (a, f, n) = (app.clone(), app.clone(), app.clone());
    wait_until_idle(
        move || active_runs(&a),
        move || f.state::<UpdateState>().forced(),
        move |active| {
            let _ = n.emit(WAITING_EVENT, serde_json::json!({ "active": active }));
        },
        WAIT_POLL,
    )
    .await;
    let _ = app.emit(WAITING_EVENT, serde_json::json!({ "active": 0 }));
    update.install(bytes).map_err(|e| format!("安装更新失败：{e}"))?;
    app.restart();
}

/// 已下载、在等任务时用户点「立即重启」：不等了，马上安装（正在跑的任务会中断）。
#[tauri::command]
pub fn install_update_now(app: AppHandle) {
    app.state::<UpdateState>().1.store(true, std::sync::atomic::Ordering::SeqCst);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn network_errors_are_explained() {
        let e = friendly_error("error sending request for url (https://github.com/x/latest.json)");
        assert!(e.starts_with("连不上 GitHub") && e.contains("error sending request"), "{e}");
        assert_eq!(friendly_error("signature mismatch"), "signature mismatch");
    }

    #[test]
    fn interval_is_30_minutes() {
        assert_eq!(CHECK_INTERVAL, Duration::from_secs(1800));
    }

    #[tokio::test]
    async fn waits_until_runs_finish() {
        // 先有 2 个、再 1 个、然后没有：推两次数量后返回
        let left = std::cell::RefCell::new(vec![0u64, 1, 2]);
        let seen = std::cell::RefCell::new(vec![]);
        wait_until_idle(|| left.borrow_mut().pop().unwrap_or(0), || false, |n| seen.borrow_mut().push(n), Duration::from_millis(1)).await;
        assert_eq!(*seen.borrow(), [2, 1]);
    }

    #[tokio::test]
    async fn force_skips_waiting() {
        let calls = std::cell::Cell::new(0);
        wait_until_idle(
            || {
                calls.set(calls.get() + 1);
                3
            },
            || true,
            |_| {},
            Duration::from_millis(1),
        )
        .await;
        assert_eq!(calls.get(), 0, "立即重启时不查任务");
    }
}

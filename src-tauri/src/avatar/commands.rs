//! 分身的 Tauri 命令。命令名和参数名与前端 `src/api.ts` 分身一节一一对应。
//!
//! 凭据库、SQLite、lark-cli 都可能阻塞，命令一律 async，阻塞部分放进 `blocking`。
//! `AvatarService::start / restart` 要求在 tokio 运行时里调用：`blocking` 用的是运行时的阻塞线程池，线程里拿得到运行时句柄。

use std::sync::Arc;

use tauri::State;

use super::abilities;
use super::lark::{AvatarLark, SystemAvatarLark, open_id_to_union};
use super::service::{AvatarService, AvatarStatus};
use super::store::{AvatarItem, AvatarStats, AvatarStore};
use crate::commands::{AppState, blocking, local_midnight_ms};
use crate::feishu::lark_cli::LarkCli;
use crate::store::avatar_config::{
    AVATAR_BOT_ID, AvatarConfig, AvatarMode, AvatarUser, CredSource, GitCredential, GitPlatform, RELEASE_KEY,
    default_categories,
};
use crate::store::config::{self, AppConfig};
use crate::store::runs::StepRecord;
use crate::store::secrets;

/// 分身事项列表每页条数。
const LIST_PAGE: u32 = 50;

/// 发版这一类不能改自动的提示。
pub const RELEASE_LOCKED: &str = "发版 / 上线一律确认，不能改";
const NO_AVATAR: &str = "还没有配置分身";

/// 放进 Tauri State 的分身服务和事项库。数据库打不开时分身不可用，命令一律返回原因，应用照常启动。
pub struct AvatarState(Result<(AvatarService, Arc<AvatarStore>), String>);

impl AvatarState {
    pub fn ready(service: AvatarService, store: Arc<AvatarStore>) -> Self {
        AvatarState(Ok((service, store)))
    }

    pub fn unavailable(err: String) -> Self {
        AvatarState(Err(err))
    }

    fn parts(&self) -> Result<&(AvatarService, Arc<AvatarStore>), String> {
        self.0.as_ref().map_err(|e| format!("分身数据库打不开：{e}"))
    }

    pub fn service(&self) -> Result<AvatarService, String> {
        Ok(self.parts()?.0.clone())
    }

    pub fn store(&self) -> Result<Arc<AvatarStore>, String> {
        Ok(self.parts()?.1.clone())
    }
}

/// 当前时间（毫秒），分身服务的时钟。
pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// 不处理名单里 ou_ 开头的 id（前端人员搜索只拿得到 open_id）换成真正的 union_id。
/// 换不到（查询失败或没有 union_id）就报错，整次保存不落盘；换完按 union_id 去重。
pub fn convert_ignore_users(
    users: &mut Vec<AvatarUser>,
    mut resolve: impl FnMut(&str) -> Result<Option<(String, String)>, String>,
) -> Result<(), String> {
    for u in users.iter_mut() {
        let id = u.union_id.trim().to_string();
        u.union_id = id.clone();
        if !id.starts_with("ou_") {
            continue;
        }
        match resolve(&id) {
            Ok(Some((union, name))) if !union.trim().is_empty() => {
                u.union_id = union.trim().to_string();
                if u.name.trim().is_empty() {
                    u.name = name;
                }
            }
            _ => {
                let who = if u.name.trim().is_empty() { id.as_str() } else { u.name.trim() };
                return Err(format!("不处理名单里 {who} 的身份换不到，请稍后再保存"));
            }
        }
    }
    let mut seen = std::collections::HashSet::new();
    users.retain(|u| !u.union_id.is_empty() && seen.insert(u.union_id.clone()));
    Ok(())
}

/// 保存前整理配置：bot id 固定、去空格、发版一类始终锁定不自动。
fn normalize(cfg: &mut AvatarConfig) {
    cfg.bot.id = AVATAR_BOT_ID.to_string();
    cfg.bot.app_id = cfg.bot.app_id.trim().to_string();
    cfg.main_skill = cfg.main_skill.trim().to_string();
    if !cfg.categories.iter().any(|c| c.key == RELEASE_KEY) {
        cfg.categories.extend(default_categories().into_iter().filter(|c| c.key == RELEASE_KEY));
    }
    for c in cfg.categories.iter_mut().filter(|c| c.key == RELEASE_KEY) {
        c.auto = false;
        c.locked = true;
    }
    for g in cfg.abilities.git_credentials.iter_mut() {
        g.host = g.host.trim().to_string();
    }
}

/// 保存前的整理和校验（可能失败的步骤都在这里）：整理字段、名单换 union_id。
pub fn prepare_config(
    mut cfg: AvatarConfig,
    resolve: impl FnMut(&str) -> Result<Option<(String, String)>, String>,
) -> Result<AvatarConfig, String> {
    normalize(&mut cfg);
    convert_ignore_users(&mut cfg.ignore_users, resolve)?;
    Ok(cfg)
}

/// 写进 config.json，返回保存后的完整配置。
fn write_config(cfg: AvatarConfig) -> Result<AppConfig, String> {
    config::update(move |c| {
        c.avatar = Some(cfg);
        Ok(())
    })
}

/// 整理、换名单后写进 config.json，返回保存后的完整配置。
pub fn save_config_impl(
    cfg: AvatarConfig,
    resolve: impl FnMut(&str) -> Result<Option<(String, String)>, String>,
) -> Result<AppConfig, String> {
    write_config(prepare_config(cfg, resolve)?)
}

/// 改一个分类的自动开关；发版 / 锁定的分类不能改。
pub fn set_category_auto_impl(key: &str, auto: bool) -> Result<AppConfig, String> {
    if key == RELEASE_KEY {
        return Err(RELEASE_LOCKED.into());
    }
    config::update(|c| {
        let av = c.avatar.as_mut().ok_or(NO_AVATAR)?;
        let cat = av.categories.iter_mut().find(|x| x.key == key).ok_or("找不到这个类型")?;
        if cat.locked {
            return Err(RELEASE_LOCKED.into());
        }
        cat.auto = auto;
        Ok(())
    })
}

pub fn set_mode_impl(mode: AvatarMode) -> Result<AppConfig, String> {
    config::update(|c| {
        c.avatar.as_mut().ok_or(NO_AVATAR)?.mode = mode;
        Ok(())
    })
}

/// 按保存后的配置重启服务；配置已落盘，启动失败单独说明。
fn restart(service: &AvatarService, cfg: &AppConfig) -> Result<(), String> {
    service.restart(cfg).map_err(|e| format!("配置已保存，但分身启动失败：{e}"))
}

/// 客户端启动时调用：有分身配置且模式不是关闭就启动（分身不看 `bot.start_with_client`，
/// 向导里固定为 false，模式本身就是开关）。顺带清理超过日志保留天数的已结束事项。必须在 tokio 运行时里调用。
pub fn start_on_launch(service: &AvatarService, store: &AvatarStore) {
    let cfg = match config::load() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("分身：读取配置失败，未启动：{e}");
            return;
        }
    };
    if let Err(e) = store.purge_older_than(cfg.log_retention_days()) {
        eprintln!("分身：清理旧事项失败：{e}");
    }
    if let Err(e) = service.start(&cfg) {
        eprintln!("分身：启动失败：{e}");
    }
}

// ───────────────────────── Tauri 命令 ─────────────────────────

#[tauri::command]
pub async fn avatar_get_config() -> Result<Option<AvatarConfig>, String> {
    blocking(|| Ok(config::load()?.avatar)).await
}

/// `attempt`：扫码创建应用时的尝试 id，App Secret 由后端暂存，这里取出存进凭据库（同 `save_bot`）。
#[tauri::command]
pub async fn avatar_save_config(
    state: State<'_, AvatarState>,
    cfg: AvatarConfig,
    attempt: Option<String>,
) -> Result<(), String> {
    let service = state.service()?;
    blocking(move || {
        // 先做可能失败的校验（名单换 union_id 等），最后才取暂存的 App Secret，失败了还能重试
        let cfg = prepare_config(cfg, open_id_to_union)?;
        if let Some(a) = attempt.filter(|a| !a.trim().is_empty()) {
            if cfg.bot.app_id.is_empty() {
                return Err("App ID 不能为空".into());
            }
            let secret = crate::feishu::registration::registered_secret(&a, &cfg.bot.app_id)?;
            secrets::set_app_secret(&cfg.bot.app_id, &secret)?;
        }
        let saved = write_config(cfg)?;
        restart(&service, &saved)
    })
    .await
}

#[tauri::command]
pub async fn avatar_set_mode(state: State<'_, AvatarState>, mode: AvatarMode) -> Result<(), String> {
    let service = state.service()?;
    blocking(move || {
        let saved = set_mode_impl(mode)?;
        restart(&service, &saved)
    })
    .await
}

#[tauri::command]
pub async fn avatar_status(state: State<'_, AvatarState>) -> Result<AvatarStatus, String> {
    Ok(state.service()?.status())
}

#[tauri::command]
pub async fn avatar_stats(state: State<'_, AvatarState>) -> Result<AvatarStats, String> {
    let store = state.store()?;
    blocking(move || store.stats(local_midnight_ms())).await
}

#[tauri::command]
pub async fn avatar_list(state: State<'_, AvatarState>, tab: String, before: Option<i64>) -> Result<Vec<AvatarItem>, String> {
    let store = state.store()?;
    blocking(move || store.list(&tab, LIST_PAGE, before)).await
}

/// 事项和它那次 AI 运行的步骤（没有运行记录时步骤为空）。
#[tauri::command]
pub async fn avatar_get(
    state: State<'_, AvatarState>,
    app: State<'_, AppState>,
    id: String,
) -> Result<Option<(AvatarItem, Vec<StepRecord>)>, String> {
    let (store, runs) = (state.store()?, app.store.clone());
    blocking(move || {
        let Some(item) = store.get_item(&id)? else { return Ok(None) };
        let steps = match item.run_id.as_deref() {
            Some(rid) => runs.get_run(rid)?.map(|(_, s)| s).unwrap_or_default(),
            None => Vec::new(),
        };
        Ok(Some((item, steps)))
    })
    .await
}

#[tauri::command]
pub async fn avatar_send(state: State<'_, AvatarState>, id: String, text: String) -> Result<AvatarItem, String> {
    let service = state.service()?;
    service.send_item(&id, &text).await
}

/// 「合并并回复」：合并审查准入的 PR，成功后发出回复（`text` 为空时只合并）。
#[tauri::command]
pub async fn avatar_merge(state: State<'_, AvatarState>, id: String, text: String) -> Result<AvatarItem, String> {
    let service = state.service()?;
    service.merge_item(&id, &text).await
}

#[tauri::command]
pub async fn avatar_ignore(state: State<'_, AvatarState>, id: String) -> Result<(), String> {
    let service = state.service()?;
    blocking(move || service.ignore_item(&id).map(|_| ())).await
}

#[tauri::command]
pub async fn avatar_self_reply(state: State<'_, AvatarState>, id: String) -> Result<(), String> {
    let service = state.service()?;
    blocking(move || service.self_reply_item(&id).map(|_| ())).await
}

/// 分类开关只换服务里的配置，不重启（不打断正在处理的事项）。
#[tauri::command]
pub async fn avatar_set_category_auto(state: State<'_, AvatarState>, key: String, auto: bool) -> Result<(), String> {
    let service = state.service()?;
    blocking(move || {
        let saved = set_category_auto_impl(&key, auto)?;
        service.reload_config(&saved);
        Ok(())
    })
    .await
}

/// API Key 存进系统钥匙串，键名与服务读取时一致（`abilities::keyring_key`）。
#[tauri::command]
pub async fn avatar_save_git_key(platform: GitPlatform, host: String, key: String) -> Result<(), String> {
    blocking(move || {
        let host = host.trim().to_string();
        let key = key.trim().to_string();
        if host.is_empty() {
            return Err("请先填域名".into());
        }
        if key.is_empty() {
            return Err("API Key 不能为空".into());
        }
        let cred = GitCredential { platform, host, source: CredSource::Keyring };
        secrets::set(&abilities::keyring_key(&cred), &key)
    })
    .await
}

/// 检查 Git 凭据：返回问题列表，空表示全部读得到。
#[tauri::command]
pub async fn avatar_check_creds() -> Result<Vec<String>, String> {
    blocking(|| {
        let Some(av) = config::load()?.avatar else { return Ok(Vec::new()) };
        Ok(abilities::cred_env(&av.abilities.git_credentials, secrets::get).1)
    })
    .await
}

/// 当前 lark-cli 登录用户的姓名，和缺的用户身份权限。
#[tauri::command]
pub async fn avatar_check_identity() -> Result<(String, Vec<String>), String> {
    blocking(|| {
        let cli = LarkCli::detect()?;
        let ids = cli.current_user()?;
        let name = cli.user_name(&ids.union_id)?;
        let missing = SystemAvatarLark.scopes_ok()?;
        Ok((name, missing))
    })
    .await
}

/// 发送人的姓名和头像（分身页面显示用，进程内缓存）。
#[tauri::command]
pub async fn avatar_user_profile(id: String) -> Result<super::lark::UserProfile, String> {
    blocking(move || super::lark::user_profile(&id)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::config::Bot;
    use crate::test_support::test_home;

    fn cfg() -> AvatarConfig {
        AvatarConfig::new(Bot::new_default(AVATAR_BOT_ID, "小李助理", "cli_x"), "my-skill".into())
    }

    fn no_lookup(_: &str) -> Result<Option<(String, String)>, String> {
        panic!("不该查询")
    }

    #[test]
    fn save_config_roundtrip() {
        let _home = test_home();
        let mut c = cfg();
        c.ignore_users.push(AvatarUser { union_id: "on_a".into(), name: "甲".into() });
        save_config_impl(c.clone(), no_lookup).unwrap();
        assert_eq!(config::load().unwrap().avatar, Some(c));
    }

    #[test]
    fn set_category_auto_rejects_release() {
        let _home = test_home();
        save_config_impl(cfg(), no_lookup).unwrap();
        assert_eq!(set_category_auto_impl(RELEASE_KEY, true).unwrap_err(), RELEASE_LOCKED);
        let av = config::load().unwrap().avatar.unwrap();
        assert!(av.categories.iter().any(|x| x.key == RELEASE_KEY && !x.auto));
        // 其它分类可以改
        set_category_auto_impl("prog", false).unwrap();
        let av = config::load().unwrap().avatar.unwrap();
        assert!(!av.categories.iter().find(|x| x.key == "prog").unwrap().auto);
    }

    #[test]
    fn set_category_auto_without_config_errors() {
        let _home = test_home();
        assert_eq!(set_category_auto_impl("prog", true).unwrap_err(), NO_AVATAR);
    }

    #[test]
    fn save_forces_release_locked() {
        let _home = test_home();
        let mut c = cfg();
        for x in c.categories.iter_mut() {
            if x.key == RELEASE_KEY {
                x.auto = true;
                x.locked = false;
            }
        }
        let saved = save_config_impl(c, no_lookup).unwrap().avatar.unwrap();
        assert!(saved.categories.iter().any(|x| x.key == RELEASE_KEY && !x.auto && x.locked));
    }

    #[test]
    fn save_adds_missing_release_category() {
        let _home = test_home();
        let mut c = cfg();
        c.categories.retain(|x| x.key != RELEASE_KEY);
        let saved = save_config_impl(c, no_lookup).unwrap().avatar.unwrap();
        let rel: Vec<_> = saved.categories.iter().filter(|x| x.key == RELEASE_KEY).collect();
        assert_eq!(rel.len(), 1);
        assert!(rel[0].locked && !rel[0].auto);
        assert_eq!(rel[0].name, "发版 / 上线");
    }

    #[test]
    fn unavailable_state_reports_db_error() {
        let s = AvatarState::unavailable("磁盘满了".into());
        assert_eq!(s.store().err().unwrap(), "分身数据库打不开：磁盘满了");
        assert!(s.service().is_err());
    }

    #[test]
    fn ignore_users_ou_converted_via_resolver() {
        let _home = test_home();
        let mut c = cfg();
        c.ignore_users = vec![
            AvatarUser { union_id: "ou_1".into(), name: String::new() },
            AvatarUser { union_id: "on_2".into(), name: "乙".into() },
            // 换完和已有的重复，去重
            AvatarUser { union_id: "ou_2".into(), name: "乙".into() },
        ];
        let mut asked = Vec::new();
        let saved = save_config_impl(c, |o| {
            asked.push(o.to_string());
            Ok(Some((o.replace("ou_", "on_"), format!("名{o}"))))
        })
        .unwrap()
        .avatar
        .unwrap();
        assert_eq!(asked, ["ou_1", "ou_2"], "只查 ou_ 开头的");
        assert_eq!(
            saved.ignore_users,
            [
                AvatarUser { union_id: "on_1".into(), name: "名ou_1".into() },
                AvatarUser { union_id: "on_2".into(), name: "乙".into() },
            ]
        );
    }

    #[test]
    fn ignore_users_conversion_failure_blocks_save() {
        let _home = test_home();
        let mut c = cfg();
        c.ignore_users = vec![AvatarUser { union_id: "ou_x".into(), name: "张三".into() }];
        let err = save_config_impl(c.clone(), |_| Err("超时".into())).unwrap_err();
        assert_eq!(err, "不处理名单里 张三 的身份换不到，请稍后再保存");
        assert!(config::load().unwrap().avatar.is_none(), "失败时不落盘");
        // 接口成功但没有 union_id 也算换不到
        let err = save_config_impl(c, |_| Ok(None)).unwrap_err();
        assert!(err.contains("张三"));
    }
}

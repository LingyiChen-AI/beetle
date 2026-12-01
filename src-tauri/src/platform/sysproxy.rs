//! 给不认系统代理的 CLI（目前是 agy）找代理。
//!
//! agy（Go 程序）只认 `HTTPS_PROXY` / `HTTP_PROXY` 环境变量，不读 Windows 的系统代理（Clash 等设在
//! 「Internet 设置」里的那个）。Beetle 开机自启时进程里没有这些变量，agy 连不上 Google 服务就一直卡住
//! （2026-12-01 实测：去掉代理变量后 `agy models` 40 秒无输出，带上 `http://127.0.0.1:7890` 3 秒完成）。
//! 取代理的顺序：客户端设置里的代理 → 本进程的代理环境变量 → Windows 系统代理。

/// 本进程环境里的代理（按常见优先级）。
fn env_proxy() -> Option<String> {
    ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"]
        .iter()
        .find_map(|k| std::env::var(k).ok())
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// 解析 `reg query "HKCU\...\Internet Settings"` 的输出：`ProxyEnable` 为 1 时返回 `ProxyServer` 对应的代理地址。
/// `ProxyServer` 可能是 `host:port`，也可能是 `http=h:p;https=h:p;socks=h:p`（优先 https，其次 http）。
pub fn parse_reg_output(out: &str) -> Option<String> {
    let value = |name: &str| -> Option<String> {
        out.lines().find_map(|l| {
            let mut parts = l.split_whitespace();
            (parts.next()? == name).then(|| {
                let _ty = parts.next();
                parts.collect::<Vec<_>>().join(" ")
            })
        })
    };
    let enabled = value("ProxyEnable")?;
    let on = enabled.trim().trim_start_matches("0x").parse::<u32>().ok()? != 0;
    if !on {
        return None;
    }
    let server = value("ProxyServer")?.trim().to_string();
    if server.is_empty() {
        return None;
    }
    let addr = if server.contains('=') {
        let pick = |scheme: &str| {
            server.split(';').find_map(|kv| {
                let (k, v) = kv.split_once('=')?;
                (k.trim().eq_ignore_ascii_case(scheme) && !v.trim().is_empty()).then(|| v.trim().to_string())
            })
        };
        pick("https").or_else(|| pick("http"))?
    } else {
        server
    };
    Some(if addr.contains("://") { addr } else { format!("http://{addr}") })
}

/// Windows 系统代理（「Internet 设置」里启用的那个）；没开或不是 Windows 返回 None。
pub fn system_proxy() -> Option<String> {
    #[cfg(windows)]
    {
        use std::process::{Command, Stdio};
        let mut cmd = Command::new("reg");
        cmd.args(["query", r"HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let child = super::proc::spawn_hidden(&mut cmd).ok()?;
        let out = super::proc::wait_output_timeout(child, std::time::Duration::from_secs(5)).ok()?;
        parse_reg_output(&String::from_utf8_lossy(&out.stdout))
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// agy 用的代理：客户端设置 → 本进程环境变量 → Windows 系统代理。
pub fn agy_proxy(configured: Option<String>) -> Option<String> {
    configured
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .or_else(env_proxy)
        .or_else(system_proxy)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ON: &str = "\r\nHKEY_CURRENT_USER\\Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings\r\n    ProxyEnable    REG_DWORD    0x1\r\n    ProxyServer    REG_SZ    127.0.0.1:7890\r\n    ProxyOverride    REG_SZ    localhost;127.*\r\n";

    #[test]
    fn parses_enabled_proxy() {
        assert_eq!(parse_reg_output(ON).as_deref(), Some("http://127.0.0.1:7890"));
    }

    #[test]
    fn disabled_or_missing_returns_none() {
        assert_eq!(parse_reg_output(&ON.replace("0x1", "0x0")), None);
        assert_eq!(parse_reg_output("    ProxyEnable    REG_DWORD    0x1\r\n"), None);
        assert_eq!(parse_reg_output(""), None);
    }

    #[test]
    fn per_scheme_server_prefers_https() {
        let s = ON.replace("127.0.0.1:7890", "http=10.0.0.1:80;https=10.0.0.2:443;socks=10.0.0.3:1080");
        assert_eq!(parse_reg_output(&s).as_deref(), Some("http://10.0.0.2:443"));
        let s = ON.replace("127.0.0.1:7890", "http=10.0.0.1:80;socks=10.0.0.3:1080");
        assert_eq!(parse_reg_output(&s).as_deref(), Some("http://10.0.0.1:80"));
        let s = ON.replace("127.0.0.1:7890", "socks=10.0.0.3:1080");
        assert_eq!(parse_reg_output(&s), None);
    }

    #[test]
    fn configured_proxy_wins() {
        assert_eq!(agy_proxy(Some(" http://p:1 ".into())).as_deref(), Some("http://p:1"));
    }
}

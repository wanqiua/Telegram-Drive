//! Resolve the OS proxy without changing the user's operating-system settings.
use crate::vpn_optimizer::ProxyConfig;

fn parse(value: &str, scheme: &str) -> Result<ProxyConfig, String> {
    let value = value.trim();
    let url = reqwest::Url::parse(&if value.contains("://") {
        value.into()
    } else {
        format!("{scheme}://{value}")
    })
    .map_err(|_| "Invalid system proxy address".to_string())?;
    let proxy_type = match url.scheme() {
        "socks5" | "socks5h" => "socks5",
        "http" => "http",
        "https" => "https",
        _ => return Err("Unsupported system proxy protocol".into()),
    };
    let host = url
        .host_str()
        .ok_or("System proxy host is missing")?
        .trim_matches(['[', ']'])
        .to_string();
    let port = url.port_or_known_default().unwrap_or(1080);
    if port == 0
        || !matches!(url.path(), "" | "/")
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("Invalid system proxy address".into());
    }
    let decode = |value: &str| {
        urlencoding::decode(value)
            .map(|v| v.into_owned())
            .map_err(|_| "Invalid system proxy credentials".to_string())
    };
    Ok(ProxyConfig {
        enabled: true,
        proxy_type: proxy_type.into(),
        host,
        port,
        username: decode(url.username())?,
        password: decode(url.password().unwrap_or_default())?,
    })
}

fn static_proxy(value: &str) -> Result<Option<ProxyConfig>, String> {
    let parts: Vec<_> = value
        .split(';')
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .collect();
    for key in ["socks", "https", "http"] {
        if let Some(address) = parts.iter().find_map(|v| {
            v.split_once('=')
                .filter(|(name, _)| name.eq_ignore_ascii_case(key))
                .map(|(_, address)| address)
        }) {
            // Windows https= means an HTTP CONNECT proxy for HTTPS destinations.
            return parse(address, if key == "socks" { "socks5" } else { "http" }).map(Some);
        }
    }
    if parts.len() == 1 && !parts[0].contains('=') {
        return parse(parts[0], "http").map(Some);
    }
    if parts.is_empty() {
        Ok(None)
    } else {
        Err("No supported system proxy was found; configure a manual proxy".into())
    }
}

pub(crate) fn discover() -> Result<Option<ProxyConfig>, String> {
    #[cfg(feature = "native-e2e")]
    if let Some(path) = std::env::var_os("TELEGRAM_DRIVE_NATIVE_SYSTEM_PROXY") {
        let path = std::path::PathBuf::from(path);
        if path
            .parent()
            .is_some_and(|root| root.join(".native-e2e-fixture").is_file())
        {
            return static_proxy(&std::fs::read_to_string(path).map_err(|e| e.to_string())?);
        }
        return Err("System proxy fixture is not isolated".into());
    }
    #[cfg(target_os = "windows")]
    if let Some(proxy) = platform_proxy()? {
        return Ok(Some(proxy));
    }
    for key in [
        "ALL_PROXY",
        "all_proxy",
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
    ] {
        if let Ok(value) = std::env::var(key) {
            if !value.trim().is_empty() {
                return parse(&value, "http").map(Some);
            }
        }
    }
    platform_proxy()
}

#[cfg(target_os = "windows")]
fn platform_proxy() -> Result<Option<ProxyConfig>, String> {
    use windows_sys::Win32::{
        Foundation::GlobalFree,
        Networking::WinHttp::{
            WinHttpGetIEProxyConfigForCurrentUser, WINHTTP_CURRENT_USER_IE_PROXY_CONFIG,
        },
    };
    let mut config: WINHTTP_CURRENT_USER_IE_PROXY_CONFIG = unsafe { std::mem::zeroed() };
    if unsafe { WinHttpGetIEProxyConfigForCurrentUser(&mut config) } == 0 {
        return Ok(None);
    }
    fn text(value: windows_sys::core::PWSTR) -> String {
        if value.is_null() {
            return String::new();
        }
        let mut len = 0;
        unsafe {
            while *value.add(len) != 0 {
                len += 1;
            }
            String::from_utf16_lossy(std::slice::from_raw_parts(value, len))
        }
    }
    let proxy = text(config.lpszProxy);
    let pac = !config.lpszAutoConfigUrl.is_null() || config.fAutoDetect != 0;
    for pointer in [
        config.lpszProxy,
        config.lpszProxyBypass,
        config.lpszAutoConfigUrl,
    ] {
        if !pointer.is_null() {
            unsafe {
                GlobalFree(pointer.cast());
            }
        }
    }
    if !proxy.is_empty() {
        static_proxy(&proxy)
    } else if pac {
        Err("System proxy uses automatic configuration (PAC/WPAD); configure its HTTP or SOCKS5 endpoint manually".into())
    } else {
        Ok(None)
    }
}

#[cfg(target_os = "macos")]
fn platform_proxy() -> Result<Option<ProxyConfig>, String> {
    let output = std::process::Command::new("/usr/sbin/scutil")
        .arg("--proxy")
        .output()
        .map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&output.stdout);
    let value = |key: &str| {
        text.lines().find_map(|line| {
            line.trim()
                .split_once(':')
                .filter(|(name, _)| name.trim() == key)
                .map(|(_, v)| v.trim())
        })
    };
    for (kind, scheme) in [("SOCKS", "socks5"), ("HTTPS", "http"), ("HTTP", "http")] {
        if value(&format!("{kind}Enable")) == Some("1") {
            return parse(
                &format!(
                    "{}:{}",
                    value(&format!("{kind}Proxy")).ok_or("Missing system proxy host")?,
                    value(&format!("{kind}Port")).ok_or("Missing system proxy port")?
                ),
                scheme,
            )
            .map(Some);
        }
    }
    Ok(None)
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn platform_proxy() -> Result<Option<ProxyConfig>, String> {
    Ok(None)
}

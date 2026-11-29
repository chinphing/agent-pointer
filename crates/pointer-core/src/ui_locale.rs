//! 宿主界面语言：容器里的浏览器界面语言要跟着宿主的系统语言走。
//!
//! 镜像自身是 `LANG=C.UTF-8`（见 `docker/base.Dockerfile`），不注入的话中文宿主的
//! 浏览器也是英文界面。这里把宿主语言解析成两种写法：
//!
//! - **BCP-47**（`zh-CN`）：Chrome 的 `--lang` 和 `POINTER_UI_LANG`；
//! - **POSIX**（`zh_CN.UTF-8`）：`LANG` / `LC_ALL`，让容器里的命令行工具也跟上。
//!
//! 解析不出来就返回 `None`，调用方**不注入**——宁可留镜像默认（英文界面），
//! 也不要硬塞 `en-US` 把中文宿主变成英文。
//!
//! 语言只在**容器创建时**读一次：宿主换了系统语言，已存在的容器不会变，重建容器
//! 才生效（容器契约变更会 +`SPEC_VERSION`，见 `env/docker.rs`）。

/// 宿主界面语言（`zh-CN` 这类 BCP-47 标签）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiLocale {
    bcp47: String,
}

impl UiLocale {
    /// 解析 macOS / POSIX 的 locale 写法。
    ///
    /// 接受 `zh_CN`、`zh_CN.UTF-8`、`zh-Hans-CN`、`en_US@currency=USD`；
    /// `C` / `POSIX` / `C.UTF-8` / 空串 / 畸形值返回 `None`——这些不是"语言"，
    /// 注进容器只会把界面搞成英文或触发 setlocale 报错。
    ///
    /// 结果统一成 `language[-REGION]`：script 子标签（`zh-Hans-CN` 的 `Hans`）会被
    /// 丢掉，因为 Chrome 的 `--lang` 只认 `zh-CN` 这种形态，带 script 反而匹配不上。
    pub fn parse(raw: &str) -> Option<Self> {
        // `zh_CN.UTF-8` / `en_US@currency=USD` → 去掉字符集与修饰符。
        let base = raw.trim().split(['.', '@']).next().unwrap_or("").trim();
        if base.is_empty() {
            return None;
        }
        let mut parts = base.split(['_', '-']);
        let language = parts.next().unwrap_or("");
        if !(2..=3).contains(&language.len()) || !language.chars().all(|c| c.is_ascii_alphabetic())
        {
            return None;
        }
        let mut bcp47 = language.to_ascii_lowercase();
        for part in parts {
            if part.is_empty() {
                continue;
            }
            // 地区子标签：2 位字母（CN / US）或 3 位数字（419）。4 位字母是 script，
            // 其余是未知子标签——都跳过，只留 `language-REGION`。
            let is_region = (part.len() == 2 && part.chars().all(|c| c.is_ascii_alphabetic()))
                || (part.len() == 3 && part.chars().all(|c| c.is_ascii_digit()));
            if is_region {
                bcp47.push('-');
                bcp47.push_str(&part.to_ascii_uppercase());
                break;
            }
        }
        Some(Self { bcp47 })
    }

    /// BCP-47 标签（`zh-CN`）：Chrome `--lang` / `POINTER_UI_LANG` 用。
    pub fn bcp47(&self) -> &str {
        &self.bcp47
    }

    /// POSIX 写法（`zh_CN`）：`LANGUAGE` 用。
    pub fn posix(&self) -> String {
        self.bcp47.replace('-', "_")
    }

    /// 带字符集的 POSIX 写法（`zh_CN.UTF-8`）：`LANG` / `LC_ALL` 用。
    pub fn posix_utf8(&self) -> String {
        format!("{}.UTF-8", self.posix())
    }
}

/// 宿主系统语言。解析不出来返回 `None`（调用方不注入）。
///
/// macOS 读 `AppleLocale`（本机是 `zh_CN`），其他平台看 `LC_ALL` / `LC_MESSAGES` /
/// `LANG`。结果进程内缓存：语言不会在运行中变，而建容器本来就少。
pub fn host_ui_locale() -> Option<UiLocale> {
    static CACHED: std::sync::OnceLock<Option<UiLocale>> = std::sync::OnceLock::new();
    CACHED.get_or_init(detect).clone()
}

fn detect() -> Option<UiLocale> {
    #[cfg(target_os = "macos")]
    {
        if let Some(locale) = apple_locale().and_then(|raw| UiLocale::parse(&raw)) {
            return Some(locale);
        }
    }
    #[cfg(windows)]
    {
        // Windows 没有 POSIX 环境变量，走系统 API（复用 i18n 的那份实现）。
        if let Some(locale) = crate::i18n::os_language_tag().and_then(|raw| UiLocale::parse(&raw)) {
            return Some(locale);
        }
    }
    locale_from_values(["LC_ALL", "LC_MESSAGES", "LANG"].map(|key| std::env::var(key).ok()))
}

/// 按优先级挑第一个**能解析**的值。
///
/// 不能"取第一个非空值就完事"：`LC_ALL=C.UTF-8` + `LANG=zh_CN.UTF-8` 很常见
/// （CI、sudo、systemd 都会这么设），跳过解析失败的那个才能拿到真正的中文。
fn locale_from_values<I>(values: I) -> Option<UiLocale>
where
    I: IntoIterator<Item = Option<String>>,
{
    values
        .into_iter()
        .flatten()
        .find_map(|value| UiLocale::parse(&value))
}

#[cfg(target_os = "macos")]
fn apple_locale() -> Option<String> {
    // `defaults` 读的是 cfprefsd 的全局域，正常几毫秒返回；容器创建本身还有 30s
    // 总预算（`DOCKER_CREATE_DEADLINE`），这里不再单独设超时。
    let out = std::process::Command::new("defaults")
        .args(["read", "-g", "AppleLocale"])
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        log::warn!("ui_locale: defaults read AppleLocale 失败");
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!text.is_empty()).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_posix_and_apple_shapes() {
        let cases = [
            ("zh_CN", "zh-CN"),
            ("zh_CN.UTF-8", "zh-CN"),
            ("en_US.UTF-8", "en-US"),
            ("en_US", "en-US"),
            ("zh-Hans-CN", "zh-CN"),
            ("zh-Hant-TW", "zh-TW"),
            ("en_US@currency=USD", "en-US"),
            ("de", "de"),
            ("es_419", "es-419"),
        ];
        for (raw, expected) in cases {
            let locale = UiLocale::parse(raw).unwrap_or_else(|| panic!("应能解析 {raw}"));
            assert_eq!(locale.bcp47(), expected, "raw={raw}");
        }
    }

    #[test]
    fn rejects_values_that_are_not_a_language() {
        // `C.UTF-8` 是镜像默认值，不是语言；注进容器只会把界面钉死在英文。
        for raw in ["", "   ", "C", "C.UTF-8", "POSIX", "!!", "_CN", "e"] {
            assert!(
                UiLocale::parse(raw).is_none(),
                "{raw:?} 不该被当成界面语言"
            );
        }
    }

    #[test]
    fn renders_posix_forms() {
        let locale = UiLocale::parse("zh_CN.UTF-8").expect("zh_CN");
        assert_eq!(locale.posix(), "zh_CN");
        assert_eq!(locale.posix_utf8(), "zh_CN.UTF-8");
        assert_eq!(locale.bcp47(), "zh-CN");
    }

    /// `LC_ALL=C.UTF-8` 排在前面时不能就此放弃——后面还有 `LANG=zh_CN.UTF-8`。
    #[test]
    fn skips_unparseable_values_and_keeps_looking() {
        let values = [
            Some("C.UTF-8".to_string()),
            None,
            Some("zh_CN.UTF-8".to_string()),
        ];
        let locale = locale_from_values(values).expect("应跳过 C.UTF-8 拿到中文");
        assert_eq!(locale.bcp47(), "zh-CN");
    }

    #[test]
    fn no_values_means_no_injection() {
        let values = [Some("C.UTF-8".to_string()), Some(String::new()), None];
        assert!(locale_from_values(values).is_none());
    }

    /// 真机冒烟：宿主语言解析出来时形态必须合法（`zh-CN`）；解析不出来也是正常结果。
    #[test]
    fn host_locale_shape_is_sane_when_detected() {
        let Some(locale) = host_ui_locale() else {
            eprintln!("host_ui_locale: 未解析出宿主语言（不注入）");
            return;
        };
        eprintln!("host_ui_locale: {} / {}", locale.bcp47(), locale.posix_utf8());
        let mut parts = locale.bcp47().split('-');
        let language = parts.next().unwrap_or("");
        assert!(
            (2..=3).contains(&language.len())
                && language.chars().all(|c| c.is_ascii_lowercase()),
            "语言子标签不合法：{}",
            locale.bcp47()
        );
        for part in parts {
            let region = (part.len() == 2 && part.chars().all(|c| c.is_ascii_uppercase()))
                || (part.len() == 3 && part.chars().all(|c| c.is_ascii_digit()));
            assert!(region, "地区子标签不合法：{}", locale.bcp47());
        }
    }
}

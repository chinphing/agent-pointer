//! RemoteEnv：`EnvdBackedEnv<RemoteControl>`——E2B 兼容控制面 + 共享 envd 数据面。
//!
//! - **控制面** [`RemoteControl`]：`POST/DELETE /sandboxes`、卷注册。
//! - **数据面** [`super::envd_env::EnvdEnv`]：与 Docker 共用。
//! - **外壳** [`super::envd_backed::EnvdBackedEnv`]：唯一 `Environment` 转发。

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};

use super::envd_backed::{EnvdBackedEnv, SandboxControl};
use super::envd_env::{EnvdEnv, EnvdEnvSpec};
use super::pathmap::{Mount, PathMap};
use super::{Capabilities, EnvKind};

pub const DEFAULT_CONTROL_URL: &str = "http://127.0.0.1:3000";
pub const DEFAULT_TEMPLATE: &str = "debian:bookworm-slim";
const READY_WAIT: Duration = Duration::from_secs(30);

/// 创建一个远端环境的参数。业务层只填这些，不碰 envd 的 metadata JSON。
#[derive(Debug, Clone)]
pub struct RemoteSpec {
    /// 控制面 base URL（e2b-local 默认 `http://127.0.0.1:3000`）。
    pub control_url: String,
    /// 镜像 / 模板 id。
    pub template: String,
    /// 沙箱存活上限（秒）。
    pub timeout_secs: u64,
    /// agent 可见的工作区根（guest 路径）。
    pub workspace_root: PathBuf,
    /// agent 可见的技能根（guest 路径）。
    pub skills_root: PathBuf,
    /// agent 可见的家目录（guest 路径）。
    pub home_root: PathBuf,
    /// 挂载表。由 provider 序列化进请求，业务层不感知。
    pub mounts: Vec<Mount>,
    /// 模板里是否带图形桌面（Xvfb + xdotool + x11vnc）。
    ///
    /// 默认值由**档位**决定（`desktop` → true，其余 → false），`[environment] desktop`
    /// 显式配置时覆盖它；见 `session_env::remote_desktop`。为真时
    /// `capabilities().desktop` 也为真，计算机工具会把它当"自己的桌面"，
    /// 走沙箱内的 xdotool 而不是宿主。
    pub desktop: bool,
    /// e2b-local 的卷宿主目录（`docker.volume_host_path`）。
    ///
    /// 有值 → 发 `volumeMounts`（每个挂载点在宿主侧建 `<dir>/<slug>` → 宿主目录的符号链接）；
    /// 无值 → 退回 Cube 的 `metadata["host-mount"]`。
    pub volume_host_path: Option<PathBuf>,
}

impl Default for RemoteSpec {
    fn default() -> Self {
        Self {
            desktop: false,
            control_url: DEFAULT_CONTROL_URL.to_string(),
            template: DEFAULT_TEMPLATE.to_string(),
            timeout_secs: 900,
            workspace_root: PathBuf::from(crate::env::mounts::GUEST_DEFAULT_WORKSPACE),
            skills_root: PathBuf::from("/skills"),
            home_root: PathBuf::from(crate::env::mounts::GUEST_HOME),
            mounts: Vec::new(),
            volume_host_path: None,
        }
    }
}

/// 桌面能力：有桌面就跟容器档位一样（其余权限位和 headless 相同）。
fn desktop_capabilities(desktop: bool) -> Capabilities {
    if desktop {
        Capabilities::desktop()
    } else {
        Capabilities::headless()
    }
}


/// Remote 控制面状态（网关 + sandbox id）。
#[derive(Clone)]
pub struct RemoteControl {
    control_url: String,
    sandbox_id: String,
    http: reqwest::blocking::Client,
}

impl std::fmt::Debug for RemoteControl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteControl")
            .field("sandbox_id", &self.sandbox_id)
            .field("control_url", &self.control_url)
            .finish()
    }
}

impl SandboxControl for RemoteControl {
    fn destroy(&self) -> Result<()> {
        super::run_blocking(|| {
            let resp = self
                .http
                .delete(format!(
                    "{}/sandboxes/{}",
                    self.control_url, self.sandbox_id
                ))
                .timeout(Duration::from_secs(60))
                .send()
                .context("destroy sandbox: request failed")?;
            let status = resp.status();
            if status.is_success() || status.as_u16() == 404 {
                return Ok(());
            }
            let body = resp.bytes().unwrap_or_default();
            bail!(
                "destroy sandbox failed: HTTP {} {}",
                status.as_u16(),
                snippet(&body)
            );
        })
    }
}

/// 远端环境 = Remote 控制面 + 共享 envd 数据面。
pub type RemoteEnv = EnvdBackedEnv<RemoteControl>;

impl RemoteEnv {
    /// 建一个沙箱并等到它可执行。
    pub fn create(spec: &RemoteSpec) -> Result<Self> {
        super::run_blocking(|| {
            let http = build_client()?;
            let volume_names = match spec.volume_host_path.as_deref() {
                Some(dir) => {
                    let names = volume_names_for(dir, &spec.mounts);
                    ensure_volumes(&http, &spec.control_url, dir, &names)?;
                    names
                }
                None => Vec::new(),
            };
            let body = build_create_body(spec, &volume_names);
            let resp = http
                .post(format!("{}/sandboxes", spec.control_url.trim_end_matches('/')))
                .timeout(Duration::from_secs(120))
                .json(&body)
                .send()
                .context("create sandbox: request failed")?;
            let status = resp.status();
            let text = resp.text().unwrap_or_default();
            if !status.is_success() {
                bail!(
                    "create sandbox failed: HTTP {} {}",
                    status.as_u16(),
                    snippet(text.as_bytes())
                );
            }
            let v: Value = serde_json::from_str(&text).context("create sandbox: bad JSON")?;
            let sandbox_id = v
                .get("sandboxID")
                .and_then(|x| x.as_str())
                .ok_or_else(|| anyhow!("create sandbox: missing sandboxID in {text}"))?
                .to_string();
            let envd_url = v
                .get("envdURL")
                .and_then(|x| x.as_str())
                .ok_or_else(|| anyhow!("create sandbox: missing envdURL in {text}"))?
                .trim_end_matches('/')
                .to_string();

            let dataplane = EnvdEnv::connect(EnvdEnvSpec {
                envd_url,
                workspace_root: spec.workspace_root.clone(),
                skills_root: spec.skills_root.clone(),
                home_root: spec.home_root.clone(),
                data_root: PathBuf::from(crate::workspace_resolve::SANDBOX_DATA_ROOT),
                path_map: PathMap::new(spec.mounts.clone()),
                kind: EnvKind::Headless,
                capabilities: desktop_capabilities(spec.desktop),
                enforce_guest_map: false,
                // 远端镜像不固定，第一次问的时候探测 `uname -s`。
                guest_os_hint: None,
                default_env: Default::default(),
                guest_user: None,
            })?;
            dataplane.prepare_dirs()?;
            // 额外确认 Process 可跑（health 通过不等于 Start 可用）。
            let started = std::time::Instant::now();
            let mut last = String::new();
            while started.elapsed() < READY_WAIT {
                if dataplane.probe_alive() {
                    return Ok(EnvdBackedEnv::new(
                        RemoteControl {
                            control_url: spec.control_url.trim_end_matches('/').to_string(),
                            sandbox_id,
                            http,
                        },
                        dataplane,
                    ));
                }
                last = "probe_alive failed".into();
                std::thread::sleep(Duration::from_millis(300));
            }
            bail!("sandbox {sandbox_id} not ready after {READY_WAIT:?} ({last})")
        })
    }

    /// 附着到已存在的沙箱（调试 / 测试用）。不探测。
    pub fn attach(spec: &RemoteSpec, sandbox_id: impl Into<String>, envd_url: impl Into<String>) -> Result<Self> {
        let envd_url = envd_url.into().trim_end_matches('/').to_string();
        let dataplane = EnvdEnv::connect(EnvdEnvSpec {
            envd_url,
            workspace_root: spec.workspace_root.clone(),
            skills_root: spec.skills_root.clone(),
            home_root: spec.home_root.clone(),
            data_root: PathBuf::from(crate::workspace_resolve::SANDBOX_DATA_ROOT),
            path_map: PathMap::new(spec.mounts.clone()),
            kind: EnvKind::Headless,
            capabilities: desktop_capabilities(spec.desktop),
            enforce_guest_map: false,
            // 远端镜像不固定，第一次问的时候探测 `uname -s`。
            guest_os_hint: None,
            default_env: Default::default(),
            guest_user: None,
        })?;
        Ok(EnvdBackedEnv::new(
            RemoteControl {
                control_url: spec.control_url.trim_end_matches('/').to_string(),
                sandbox_id: sandbox_id.into(),
                http: build_client()?,
            },
            dataplane,
        ))
    }

    pub fn sandbox_id(&self) -> &str {
        &self.control().sandbox_id
    }

    pub fn envd_url(&self) -> String {
        self.dataplane().envd_url().to_string()
    }

    pub fn probe_alive(&self) -> bool {
        self.dataplane().probe_alive()
    }
}

fn build_client() -> Result<reqwest::blocking::Client> {
    reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .build()
        .context("build http client")
}

/// 组装建沙箱请求体。
///
/// - 有卷名（e2b-local）→ `volumeMounts: [{name, path, readOnly}]`
/// - 无卷名（Cube）→ `metadata["host-mount"]`（Cube 专有）
///
/// `readOnly` 在 Cube 上生效，e2b-local 会忽略（实测仍是 rw）。
fn build_create_body(spec: &RemoteSpec, volume_names: &[Option<String>]) -> Value {
    let mut body = json!({
        "templateID": spec.template,
        "timeout": spec.timeout_secs,
    });
    // 按下标配对：`volume_names` 与 `spec.mounts` 等长，`None` 表示该挂载点没有卷。
    // 不能用 `zip`——卷名是过滤后的列表，zip 会把挂载安到别人的卷上（或静默丢掉）。
    let volume_mounts: Vec<Value> = spec
        .mounts
        .iter()
        .enumerate()
        .filter_map(|(i, m)| {
            let name = volume_names.get(i).and_then(|n| n.as_ref())?;
            Some(json!({
                "name": name,
                "path": m.guest.to_string_lossy(),
                "readOnly": m.read_only,
            }))
        })
        .collect();
    if !volume_mounts.is_empty() {
        body["volumeMounts"] = Value::Array(volume_mounts);
    } else if !spec.mounts.is_empty() {
        let mounts: Vec<Value> = spec
            .mounts
            .iter()
            .map(|m| {
                json!({
                    "hostPath": m.host.to_string_lossy(),
                    "mountPath": m.guest.to_string_lossy(),
                    "readOnly": m.read_only,
                })
            })
            .collect();
        body["metadata"] = json!({
            "host-mount": serde_json::to_string(&mounts).unwrap_or_else(|_| "[]".into()),
        });
    }
    body
}

/// 从挂载表挑出 e2b-local 可用的卷名。
///
/// e2b-local 只接受**卷根下的真实目录**且必须经 `POST /volumes` 注册
/// （否则报 `refusing to use unmanaged docker local volume directory`），
/// 所以：宿主目录直接在 `volume_host_path` 下 → 目录名即卷名；否则跳过并告警。
fn volume_names_for(volume_host_path: &Path, mounts: &[Mount]) -> Vec<Option<String>> {
    mounts
        .iter()
        .map(|mount| {
            if mount.host.parent() != Some(volume_host_path) {
                log::warn!(
                    "skip mount {} -> {}: e2b-local 只支持 volume_host_path 下的真实目录",
                    mount.host.display(),
                    mount.guest.display()
                );
                return None;
            }
            let name = mount
                .host
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())?;
            if !is_valid_volume_name(&name) {
                log::warn!("skip mount {}: 目录名不是合法卷名", mount.host.display());
                return None;
            }
            Some(name)
        })
        .collect()
}

/// 注册一个卷（幂等：已注册视为成功）。
///
/// e2b-local 会创建卷目录并写注册信息；如果目录已存在但没注册，网关会拒绝
/// （`refusing to use unmanaged docker local volume directory`），需要人工删掉残留目录。
pub fn ensure_volume(control_url: &str, name: &str) -> Result<()> {
    let control_url = control_url.to_string();
    let name = name.to_string();
    super::run_blocking(move || {
        let http = build_client()?;
        ensure_volume_with(&http, &control_url, &name)
    })
}

fn ensure_volume_with(
    http: &reqwest::blocking::Client,
    control_url: &str,
    name: &str,
) -> Result<()> {
    let resp = http
        .post(format!("{}/volumes", control_url.trim_end_matches('/')))
        .timeout(Duration::from_secs(60))
        .json(&json!({ "name": name }))
        .send()
        .with_context(|| format!("create volume {name}: request failed"))?;
    let status = resp.status();
    if status.is_success() || status.as_u16() == 409 {
        return Ok(());
    }
    let body = resp.bytes().unwrap_or_default();
    let text = snippet(&body);
    if text.contains("unmanaged") {
        bail!(
            "create volume {name} failed: HTTP {} {text}（该目录已存在但未注册；先删掉残留目录再重试）",
            status.as_u16()
        );
    }
    bail!("create volume {name} failed: HTTP {} {text}", status.as_u16());
}

/// 批量注册卷，并确保卷根存在。
fn ensure_volumes(
    http: &reqwest::blocking::Client,
    control_url: &str,
    volume_host_path: &Path,
    names: &[Option<String>],
) -> Result<()> {
    if names.iter().all(Option::is_none) {
        return Ok(());
    }
    std::fs::create_dir_all(volume_host_path).with_context(|| {
        format!("create volume host path {}", volume_host_path.display())
    })?;
    for name in names.iter().flatten() {
        ensure_volume_with(http, control_url, name)?;
    }
    Ok(())
}

fn is_valid_volume_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}


fn snippet(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let trimmed = text.trim();
    let clipped: String = trimmed.chars().take(400).collect();
    if trimmed.chars().count() > 400 {
        format!("{clipped}…")
    } else {
        clipped
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_flag_drives_capabilities() {
        assert!(!desktop_capabilities(false).desktop);
        assert!(desktop_capabilities(true).desktop);
        assert!(!RemoteSpec::default().desktop);
    }

    #[test]
    fn spec_defaults_match_light_layout() {
        let spec = RemoteSpec::default();
        assert_eq!(
            spec.workspace_root,
            PathBuf::from(crate::env::mounts::GUEST_DEFAULT_WORKSPACE)
        );
        assert_eq!(spec.skills_root, PathBuf::from("/skills"));
        assert_eq!(spec.home_root, PathBuf::from("/home/pointer"));
        assert!(spec.mounts.is_empty());
        assert!(spec.volume_host_path.is_none());
    }

    fn mount_pair() -> (Mount, Mount) {
        (
            Mount::new("/host/sb/alice/home", "/home/pointer", false),
            Mount::new("/home/me/.pointer/skills", "/skills/user", true),
        )
    }

    #[test]
    fn create_body_uses_volume_mounts_when_names_present() {
        let (home, skills) = mount_pair();
        let spec = RemoteSpec {
            mounts: vec![home, skills],
            volume_host_path: Some(PathBuf::from("/host/volumes")),
            ..Default::default()
        };
        let names = vec![Some("pv-a".to_string()), Some("pv-b".to_string())];
        let body = build_create_body(&spec, &names);
        let mounts = body["volumeMounts"].as_array().expect("volumeMounts");
        assert_eq!(mounts.len(), 2);
        assert_eq!(mounts[0]["name"], "pv-a");
        assert_eq!(mounts[0]["path"], "/home/pointer");
        assert_eq!(mounts[0]["readOnly"], false);
        assert_eq!(mounts[1]["path"], "/skills/user");
        assert_eq!(mounts[1]["readOnly"], true);
        assert!(body.get("metadata").is_none(), "有卷名就不该再发 host-mount");
    }

    #[test]
    fn create_body_falls_back_to_metadata_host_mount() {
        let (home, skills) = mount_pair();
        let spec = RemoteSpec {
            mounts: vec![home, skills],
            ..Default::default()
        };
        let body = build_create_body(&spec, &[]);
        let raw = body["metadata"]["host-mount"]
            .as_str()
            .expect("host-mount 字符串");
        let parsed: Value = serde_json::from_str(raw).expect("host-mount JSON");
        assert_eq!(parsed.as_array().map(|a| a.len()), Some(2));
        assert_eq!(parsed[1]["readOnly"], true);
        assert!(body.get("volumeMounts").is_none());
    }

    #[test]
    fn create_body_without_mounts_has_neither_field() {
        let spec = RemoteSpec::default();
        let body = build_create_body(&spec, &[]);
        assert!(body.get("volumeMounts").is_none());
        assert!(body.get("metadata").is_none());
    }

    #[test]
    fn volume_names_use_directory_names_under_root() {
        let volumes = tempfile::tempdir().unwrap();
        let home = volumes.path().join("alice-home");
        let skills = volumes.path().join("alice-skills");
        let mounts = vec![
            Mount::new(&home, "/home/pointer", false),
            Mount::new(&skills, "/skills", true),
        ];
        let names = volume_names_for(volumes.path(), &mounts);
        assert_eq!(
            names,
            vec![Some("alice-home".to_string()), Some("alice-skills".to_string())]
        );
    }

    #[test]
    fn volume_names_skip_mounts_outside_root() {
        let volumes = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let mounts = vec![Mount::new(outside.path(), "/skills", true)];
        let names = volume_names_for(volumes.path(), &mounts);
        assert!(
            names.iter().all(Option::is_none),
            "卷根外的宿主目录应被跳过: {names:?}"
        );
    }

    #[test]
    fn volume_names_reject_invalid_names() {
        let volumes = tempfile::tempdir().unwrap();
        let weird = volumes.path().join("bad name!");
        std::fs::create_dir_all(&weird).unwrap();
        let mounts = vec![Mount::new(&weird, "/skills", true)];
        assert!(volume_names_for(volumes.path(), &mounts)
            .iter()
            .all(Option::is_none));
    }

    #[test]
    fn volume_names_without_mounts_is_empty() {
        let volumes = tempfile::tempdir().unwrap();
        assert!(volume_names_for(volumes.path(), &[]).is_empty());
    }

    /// 卷名是**按下标**和挂载配对的。旧实现用 `zip`，过滤掉一个挂载之后
    /// 后面的挂载会被安到前一个卷名上（路径和内容全错），或者整条被丢掉。
    #[test]
    fn create_body_keeps_mounts_aligned_when_some_have_no_volume() {
        let volumes = tempfile::tempdir().unwrap();
        let inside = volumes.path().join("alice-home");
        let outside = tempfile::tempdir().unwrap();
        let mounts = vec![
            Mount::new(outside.path(), "/skills/user", true),
            Mount::new(&inside, "/home/pointer", false),
        ];

        let names = volume_names_for(volumes.path(), &mounts);
        assert_eq!(names.len(), mounts.len(), "卷名必须与挂载等长");
        assert!(names[0].is_none(), "卷根外的挂载没有卷");
        assert_eq!(names[1].as_deref(), Some("alice-home"));

        let spec = RemoteSpec {
            mounts,
            volume_host_path: Some(volumes.path().to_path_buf()),
            ..Default::default()
        };
        let body = build_create_body(&spec, &names);
        let sent = body["volumeMounts"].as_array().expect("volumeMounts");
        assert_eq!(sent.len(), 1, "只发有卷的挂载");
        assert_eq!(sent[0]["path"], "/home/pointer", "不能错位成 skills 覆盖层");
        assert_eq!(sent[0]["name"], "alice-home");
    }

}

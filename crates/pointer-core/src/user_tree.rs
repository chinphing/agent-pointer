//! 聊天之外对某个用户 home/data 的读写。不能执行命令，不能放进会话线程槽。
//!
//! 边界校验不碰宿主：卷根来自**用户卷环境**的 `home_root()` / `data_root()`，
//! 存在性与 `canonicalize` 问该环境（`Environment::metadata` / `canonicalize`）。
//! 宿主上的 `Path::exists()` / `Path::canonicalize()` 判的是进程所在的那台机器，
//! 容器档位下那两棵树根本不在宿主上。

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use anyhow::{bail, Context, Result};

use crate::env::Environment;
use crate::user_data_paths::{ensure_user_layout, UserLayout};

#[derive(Clone)]
pub struct UserTree {
    pub home: PathBuf,
    pub data: PathBuf,
    /// 用户卷的宿主视图环境：`home_root()` / `data_root()` 就是上面两棵树，
    /// 边界判定只问它。
    env: Arc<dyn Environment>,
}

impl std::fmt::Debug for UserTree {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UserTree")
            .field("home", &self.home)
            .field("data", &self.data)
            .finish_non_exhaustive()
    }
}

impl UserTree {
    pub fn open(session_user_id: &str, conversation_id: &str) -> Result<Self> {
        // 用户树就是容器要挂载的那份宿主目录：桶形态跟档位走（沙箱档位是挂载点）。
        let layout = ensure_user_layout(
            session_user_id,
            conversation_id,
            crate::env::host_view_skill_bucket_mode(),
        )?;
        // 共享技能根（系统 / 企业）的权限与容器档位同一个判定：admin 可写、普通用户
        // 只读。判定在这里做——`open` 拿得到身份，也常在请求作用域内；往下的
        // `from_layout` / `LocalEnv::for_user` 只收布尔，不依赖线程局部。
        let shared_skill_roots_writable =
            crate::env::mounts::skill_overlays_writable_for(session_user_id);
        Self::from_layout(&layout, shared_skill_roots_writable)
    }

    /// `shared_skill_roots_writable` 见 [`Self::open`]：调用方按身份判定后传进来。
    pub fn from_layout(layout: &UserLayout, shared_skill_roots_writable: bool) -> Result<Self> {
        let env = volume_env(&layout.home, &layout.data, shared_skill_roots_writable);
        Ok(Self {
            home: env.home_root().to_path_buf(),
            data: env.data_root().to_path_buf(),
            env,
        })
    }

    /// 相对段必须落在 home 或 data 里。`..` 和绝对路径拒绝。
    pub fn path_in_home(&self, rel: &Path) -> Result<PathBuf> {
        self.join_checked(self.env.home_root(), rel)
    }

    pub fn path_in_data(&self, rel: &Path) -> Result<PathBuf> {
        self.join_checked(self.env.data_root(), rel)
    }

    fn join_checked(&self, root: &Path, rel: &Path) -> Result<PathBuf> {
        if rel.is_absolute() {
            bail!("用户树路径不能是绝对路径: {}", rel.display());
        }
        for component in rel.components() {
            if matches!(component, Component::ParentDir) {
                bail!("用户树路径不能包含 ..: {}", rel.display());
            }
        }
        if root.as_os_str().is_empty() {
            bail!("会话环境缺少用户卷根: {}", rel.display());
        }
        let path = root.join(rel);
        if is_entry(&self.env, &path)? {
            let canon = self
                .env
                .canonicalize(&path)
                .with_context(|| format!("canonicalize {}", path.display()))?;
            if !canon.starts_with(root) {
                bail!("路径超出用户目录: {}", canon.display());
            }
            return Ok(canon);
        }
        if let Some(parent) = path.parent() {
            if is_entry(&self.env, parent)? {
                let parent_canon = self
                    .env
                    .canonicalize(parent)
                    .unwrap_or_else(|_| parent.to_path_buf());
                if !parent_canon.starts_with(root) {
                    bail!("路径超出用户目录: {}", path.display());
                }
            }
        }
        Ok(path)
    }
}

/// 用户卷的宿主视图环境。纯路径推导（`LocalEnv::for_user` 只做已存在路径的
/// 规范化），不建目录。
///
/// `shared_skill_roots_writable` 由调用方按身份判定（[`UserTree::open`]），
/// 决定系统 / 企业技能在这份视图里是只读还是可写。
fn volume_env(
    home: &Path,
    data: &Path,
    shared_skill_roots_writable: bool,
) -> Arc<dyn Environment> {
    Arc::new(crate::env::LocalEnv::for_user(
        home.to_path_buf(),
        data.to_path_buf(),
        data.join("workspaces"),
        shared_skill_roots_writable,
    ))
}

/// 环境里的「存在吗」：文件或目录都算（与 `Path::exists()` 同口径，断链不算）。
///
/// **报错不等于不存在**：环境拒绝解析一个词法上在卷内的路径，只可能是它经符号链接
/// 指到了卷外（`PathMap` 翻不出去）。这种「拒绝」必须当越界处理——否则软链逃逸会
/// 被当成「文件还没建」，调用方拿着卷外路径去落盘。只有真正的 NotFound 才算不存在。
fn is_entry(env: &Arc<dyn Environment>, path: &Path) -> Result<bool> {
    match env.metadata(path) {
        Ok(meta) => Ok(meta.is_file || meta.is_dir),
        Err(error) if is_not_found(&error) => Ok(false),
        Err(error) => Err(error).with_context(|| format!("路径超出用户目录: {}", path.display())),
    }
}

/// 错误链里有没有「文件不存在」。`LocalEnv` 的 `metadata` / `canonicalize` 会把
/// `std::io::Error` 挂在 context 下面；越界拒绝是纯 anyhow 文案，不带 io 错误。
fn is_not_found(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::user_data_paths::UserLayout;

    fn tree_under(tmp: &Path) -> (UserTree, PathBuf, PathBuf) {
        let home = tmp.join("home");
        let data = tmp.join("data");
        std::fs::create_dir_all(home.join(".pointer")).expect("home");
        std::fs::create_dir_all(&data).expect("data");
        let layout = UserLayout {
            home: home.clone(),
            data: data.clone(),
            created_home: false,
            skills_copied: 0,
            plugins_copied: 0,
            agents_copied: 0,
        };
        let tree = UserTree::from_layout(&layout, false).expect("tree");
        // 卷根来自环境：字段与 `home_root()` / `data_root()` 是同一份。
        assert_eq!(tree.home, tree.env.home_root());
        assert_eq!(tree.data, tree.env.data_root());
        (tree, home, data)
    }

    /// 边界校验的根来自用户卷环境：卷内相对段解析成卷内路径，
    /// 绝对路径与 `..` 一律拒绝。
    #[test]
    fn boundary_uses_the_volume_roots_and_rejects_absolute_and_parent() {
        let tmp = tempfile::tempdir().expect("tmp");
        let (tree, home, data) = tree_under(tmp.path());
        let home_root = tree.env.home_root().to_path_buf();
        let data_root = tree.env.data_root().to_path_buf();
        assert_eq!(home_root, home.canonicalize().expect("canonical home"));
        assert_eq!(data_root, data.canonicalize().expect("canonical data"));

        std::fs::write(home.join("a.txt"), b"x").expect("write");
        assert_eq!(
            tree.path_in_home(Path::new("a.txt")).expect("existing file"),
            home_root.join("a.txt")
        );
        // 还不存在的路径：父目录在卷内就照常返回（落盘时再建）。
        assert_eq!(
            tree.path_in_home(Path::new("notes/new.txt")).expect("new file"),
            home_root.join("notes").join("new.txt")
        );

        assert!(tree.path_in_home(Path::new("/etc/passwd")).is_err());
        assert!(tree.path_in_home(Path::new("../escape.txt")).is_err());
        assert!(tree.path_in_data(Path::new("a/../../escape.txt")).is_err());
    }

    /// 符号链接越界被拒：`canonicalize` 问的是环境，解开软链后仍在卷根外就拒绝。
    #[cfg(unix)]
    #[test]
    fn boundary_rejects_symlink_escapes() {
        let tmp = tempfile::tempdir().expect("tmp");
        let (tree, home, _data) = tree_under(tmp.path());
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&outside).expect("outside");
        std::fs::write(outside.join("leak.txt"), b"host-secret").expect("write leak");
        std::os::unix::fs::symlink(&outside, home.join("link")).expect("symlink");

        let err = tree
            .path_in_home(Path::new("link/leak.txt"))
            .expect_err("symlink escape must be rejected");
        assert!(
            format!("{err:#}").contains("超出用户目录"),
            "unexpected error: {err:#}"
        );
    }

    /// 身份判定结果从 `open` 一路传到 `LocalEnv::for_user`：
    /// `from_layout(.., true)`（admin）建出的树里共享技能根可写，`false` 只读。
    ///
    /// 判定本身由 `open` 用 `skill_overlays_writable_for(session_user_id)` 算，
    /// 这里锁的是「布尔有没有真的传下去」，不是判定规则。
    #[test]
    fn shared_skill_root_permission_reaches_the_volume_env() {
        let _app = crate::test_support::isolate_app_data_dir();
        let tmp = tempfile::tempdir().expect("tmp");
        let home = tmp.path().join("home");
        let data = tmp.path().join("data");
        std::fs::create_dir_all(&home).expect("home");
        std::fs::create_dir_all(&data).expect("data");
        let layout = UserLayout {
            home: home.clone(),
            data: data.clone(),
            created_home: false,
            skills_copied: 0,
            plugins_copied: 0,
            agents_copied: 0,
        };
        // 隔离的 app data 下系统技能根一定存在，且不在 home / data 里。
        let system = crate::skills::external::system_skills_dir().expect("system skills dir");

        for (writable, expect_read_only) in [(true, false), (false, true)] {
            let tree = UserTree::from_layout(&layout, writable).expect("tree");
            assert_eq!(
                tree.env.path_map().is_read_only(&system),
                expect_read_only,
                "writable={writable} 时共享技能根 read_only 应为 {expect_read_only}"
            );
        }
    }
}

//! 连接器 OAuth 凭据加密存储（设计文档 §2 / §3）。
//!
//! 目录：`{env.home_root()}/.pointer/connectors/`（与 skill / plugin 同一相对路径，不做 user_key 分桶）
//! - `.master.key`：每个环境一份 32 字节随机主密钥（base64 文本）；
//! - `.credentials.v3.json`：`{ "version": 3, "entries": { "<connector-id>": "<b64(nonce||ct)>" } }`。
//!
//! 加密：HKDF-SHA256(master_key, salt = env.home_root(), info = `pointer-connector-credentials-v3`)
//! 派生 AES-256-GCM 密钥；每次写入随机 12 字节 nonce。
//!
//! 说明：`Environment` 暂未提供 chmod / 权限接口，状态文件不再调用
//! `std::fs::set_permissions`（与技能 / 插件状态文件同一做法，依赖目录自身权限）；
//! 所有读写都走调用方传入的 `&dyn Environment`。

use crate::env::Environment;
use aes_gcm::{
    aead::{Aead, KeyInit},
    Aes256Gcm, Nonce,
};
use anyhow::{anyhow, Context, Result};
use hkdf::Hkdf;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// 凭据文件名。
pub const CREDENTIALS_FILE: &str = ".credentials.v3.json";
/// 主密钥文件名。
pub const MASTER_KEY_FILE: &str = ".master.key";

const FILE_VERSION: u32 = 3;
const HKDF_INFO: &[u8] = b"pointer-connector-credentials-v3";
const NONCE_LEN: usize = 12;
const KEY_LEN: usize = 32;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct CredentialsFile {
    #[serde(default = "default_version")]
    version: u32,
    #[serde(default)]
    entries: BTreeMap<String, String>,
}

fn default_version() -> u32 {
    FILE_VERSION
}

/// 单个环境用户目录下的连接器凭据存储。
#[derive(Clone)]
pub struct ConnectorCredentialsStore {
    env: Arc<dyn Environment>,
    dir: PathBuf,
    salt: String,
}

impl std::fmt::Debug for ConnectorCredentialsStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConnectorCredentialsStore")
            .field("dir", &self.dir)
            .finish()
    }
}

impl ConnectorCredentialsStore {
    /// 打开当前会话环境对应的连接器目录（目录不存在时在首次写入时创建）。
    pub fn for_env(env: Arc<dyn Environment>) -> Self {
        let salt = env.home_root().to_string_lossy().to_string();
        Self::for_env_with_salt(env, salt)
    }

    /// 同 [`Self::for_env`]，但显式指定 HKDF salt。
    ///
    /// 凭据文件在宿主用户树与沙箱挂载点之间共享（同一份卷），但 `home_root()`
    /// 在两侧不同（宿主路径 vs `/home/pointer`）。宿主侧读写必须沿用历史 salt
    /// 口径，否则已有密文无法解密。
    pub fn for_env_with_salt(env: Arc<dyn Environment>, salt: impl Into<String>) -> Self {
        let dir = super::registry::connectors_dir(env.as_ref());
        Self {
            env,
            dir,
            salt: salt.into(),
        }
    }

    /// 直接指定目录与 HKDF salt（测试 / 显式路径）。
    #[cfg(test)]
    pub fn in_dir(dir: PathBuf, salt: impl Into<String>) -> Self {
        let env: Arc<dyn Environment> = Arc::new(crate::env::LocalEnv::with_roots(
            dir.clone(),
            dir.clone(),
            dir.clone(),
        ));
        Self {
            env,
            dir,
            salt: salt.into(),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn credentials_path(&self) -> PathBuf {
        self.dir.join(CREDENTIALS_FILE)
    }

    fn master_key_path(&self) -> PathBuf {
        self.dir.join(MASTER_KEY_FILE)
    }

    /// 读取或创建主密钥。
    fn load_or_create_master_key(&self) -> Result<[u8; KEY_LEN]> {
        let path = self.master_key_path();
        if let Ok(raw) = self.env.read_to_string(&path) {
            let bytes = decode_b64(raw.trim()).context("解码 .master.key 失败")?;
            if bytes.len() != KEY_LEN {
                return Err(anyhow!(
                    ".master.key 长度非法：期望 {KEY_LEN} 字节，实际 {}",
                    bytes.len()
                ));
            }
            let mut key = [0u8; KEY_LEN];
            key.copy_from_slice(&bytes);
            return Ok(key);
        }
        self.env
            .create_dir_all(&self.dir)
            .with_context(|| format!("创建连接器目录失败: {}", self.dir.display()))?;
        let mut key = [0u8; KEY_LEN];
        rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut key);
        self.env
            .write_file(&path, encode_b64(&key).as_bytes())
            .with_context(|| format!("写入 {} 失败", path.display()))?;
        log::info!("connector credentials: 已创建主密钥 {}", path.display());
        Ok(key)
    }

    fn derive_key(&self, master: &[u8; KEY_LEN]) -> Result<[u8; KEY_LEN]> {
        let hk = Hkdf::<Sha256>::new(Some(self.salt.as_bytes()), master);
        let mut key = [0u8; KEY_LEN];
        hk.expand(HKDF_INFO, &mut key)
            .map_err(|_| anyhow!("HKDF 派生连接器凭据密钥失败"))?;
        Ok(key)
    }

    fn load_file(&self) -> CredentialsFile {
        self.env
            .read_to_string(&self.credentials_path())
            .ok()
            .and_then(|raw| serde_json::from_str::<CredentialsFile>(&raw).ok())
            .map(|mut f| {
                f.version = FILE_VERSION;
                f
            })
            .unwrap_or_default()
    }

    fn save_file(&self, file: &CredentialsFile) -> Result<()> {
        self.env
            .create_dir_all(&self.dir)
            .with_context(|| format!("创建连接器目录失败: {}", self.dir.display()))?;
        let path = self.credentials_path();
        let json = serde_json::to_string_pretty(file).context("序列化连接器凭据失败")?;
        let tmp = path.with_extension("tmp");
        self.env
            .write_file(&tmp, json.as_bytes())
            .with_context(|| format!("写入 {} 失败", tmp.display()))?;
        if self.env.rename(&tmp, &path).is_err() {
            self.env
                .write_file(&path, json.as_bytes())
                .with_context(|| format!("写入 {} 失败", path.display()))?;
            let _ = self.env.remove_file(&tmp);
        }
        Ok(())
    }

    /// 读取某连接器的 JSON 凭据（不存在返回 `None`）。
    pub fn load(&self, connector_id: &str) -> Result<Option<serde_json::Value>> {
        let file = self.load_file();
        let Some(blob_b64) = file.entries.get(connector_id) else {
            return Ok(None);
        };
        self.decrypt_entry(blob_b64).map(Some)
    }

    /// 一次性读取凭据文件条目；批量视图（如连接器列表）在循环外取快照，
    /// 避免每个连接器都重读 `.credentials.v3.json`。
    pub fn snapshot(&self) -> ConnectorCredentialsSnapshot {
        ConnectorCredentialsSnapshot {
            store: self.clone(),
            entries: self.load_file().entries,
        }
    }

    fn decrypt_entry(&self, blob_b64: &str) -> Result<serde_json::Value> {
        let blob = decode_b64(blob_b64).context("解码连接器凭据失败")?;
        if blob.len() <= NONCE_LEN {
            return Err(anyhow!("连接器凭据密文长度非法"));
        }
        let master = self.load_or_create_master_key()?;
        let key = self.derive_key(&master)?;
        let cipher = Aes256Gcm::new_from_slice(&key).context("AES key init")?;
        let nonce = Nonce::from_slice(&blob[..NONCE_LEN]);
        let plain = cipher
            .decrypt(nonce, &blob[NONCE_LEN..])
            .map_err(|_| anyhow!("解密连接器凭据失败（密钥不匹配或密文损坏）"))?;
        let value: serde_json::Value =
            serde_json::from_slice(&plain).context("解析连接器凭据 JSON 失败")?;
        Ok(value)
    }

    /// 加密写入某连接器的 JSON 凭据。
    pub fn save(&self, connector_id: &str, value: &serde_json::Value) -> Result<()> {
        if connector_id.trim().is_empty() {
            return Err(anyhow!("connector_id 不能为空"));
        }
        let master = self.load_or_create_master_key()?;
        let key = self.derive_key(&master)?;
        let cipher = Aes256Gcm::new_from_slice(&key).context("AES key init")?;
        let mut nonce_bytes = [0u8; NONCE_LEN];
        rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut nonce_bytes);
        let nonce = Nonce::from_slice(&nonce_bytes);
        let plain = serde_json::to_vec(value).context("序列化连接器凭据失败")?;
        let ct = cipher
            .encrypt(nonce, plain.as_slice())
            .map_err(|e| anyhow!("加密连接器凭据失败: {e}"))?;
        let mut blob = Vec::with_capacity(NONCE_LEN + ct.len());
        blob.extend_from_slice(&nonce_bytes);
        blob.extend_from_slice(&ct);
        let mut file = self.load_file();
        file.entries.insert(connector_id.to_string(), encode_b64(&blob));
        self.save_file(&file)?;
        log::info!("connector credentials: 已保存 {connector_id}");
        Ok(())
    }

    /// 删除某连接器的凭据；返回是否真的删了。
    pub fn delete(&self, connector_id: &str) -> Result<bool> {
        let mut file = self.load_file();
        let removed = file.entries.remove(connector_id).is_some();
        if removed {
            self.save_file(&file)?;
        }
        Ok(removed)
    }
}

/// 凭据文件的一次性快照：条目表已读入内存，按 id 解密时不再重读磁盘。
#[derive(Clone)]
pub struct ConnectorCredentialsSnapshot {
    store: ConnectorCredentialsStore,
    entries: BTreeMap<String, String>,
}

impl ConnectorCredentialsSnapshot {
    /// 读取某连接器的 JSON 凭据（不存在返回 `None`）。
    pub fn load(&self, connector_id: &str) -> Result<Option<serde_json::Value>> {
        let Some(blob_b64) = self.entries.get(connector_id) else {
            return Ok(None);
        };
        self.store.decrypt_entry(blob_b64).map(Some)
    }
}

fn encode_b64(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn decode_b64(text: &str) -> Result<Vec<u8>> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD
        .decode(text)
        .map_err(|e| anyhow!("base64 解码失败: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_env(home: &Path) -> Arc<dyn Environment> {
        Arc::new(crate::env::LocalEnv::with_roots(
            home.join("workspace"),
            home.join(".pointer/skills"),
            home,
        ))
    }

    #[test]
    fn save_load_delete_roundtrip() {
        let temp = tempfile::tempdir().unwrap();
        let env = test_env(temp.path());
        let store = ConnectorCredentialsStore::for_env(env.clone());
        assert_eq!(
            store.dir(),
            temp.path().join(".pointer/connectors"),
            "凭据目录必须与状态目录一致：home/.pointer/connectors"
        );
        let value = serde_json::json!({
            "accessToken": "at-123",
            "refreshToken": "rt-456",
            "expiresAt": 1_900_000_000u64
        });
        store.save("getnote", &value).unwrap();
        // 明文不应出现在文件里。
        let dir = temp.path().join(".pointer/connectors");
        let raw = std::fs::read_to_string(dir.join(CREDENTIALS_FILE)).unwrap();
        assert!(!raw.contains("at-123"));
        assert!(dir.join(MASTER_KEY_FILE).exists());
        let loaded = store.load("getnote").unwrap().unwrap();
        assert_eq!(loaded, value);
        assert!(store.load("unknown").unwrap().is_none());
        assert!(store.delete("getnote").unwrap());
        assert!(store.load("getnote").unwrap().is_none());
    }

    #[test]
    fn different_user_key_cannot_decrypt_same_blob() {
        let temp = tempfile::tempdir().unwrap();
        let alice = ConnectorCredentialsStore::in_dir(temp.path().to_path_buf(), "alice");
        alice.save("getnote", &serde_json::json!({"accessToken":"x"})).unwrap();
        // 同一目录、不同 salt → HKDF salt 不同 → 解密必须失败。
        let bob = ConnectorCredentialsStore::in_dir(temp.path().to_path_buf(), "bob");
        assert!(bob.load("getnote").is_err());
    }

    #[test]
    fn credentials_are_isolated_between_envs() {
        let temp = tempfile::tempdir().unwrap();
        let a = ConnectorCredentialsStore::for_env(test_env(&temp.path().join("user-a-home")));
        let b = ConnectorCredentialsStore::for_env(test_env(&temp.path().join("user-b-home")));
        a.save("getnote", &serde_json::json!({"accessToken":"token-a"})).unwrap();
        b.save("getnote", &serde_json::json!({"accessToken":"token-b"})).unwrap();
        assert_eq!(a.load("getnote").unwrap().unwrap()["accessToken"], "token-a");
        assert_eq!(b.load("getnote").unwrap().unwrap()["accessToken"], "token-b");
        // B 删除自己的凭据不影响 A。
        assert!(b.delete("getnote").unwrap());
        assert!(b.load("getnote").unwrap().is_none());
        assert_eq!(a.load("getnote").unwrap().unwrap()["accessToken"], "token-a");
    }

    #[test]
    fn overwrite_updates_entry() {
        let temp = tempfile::tempdir().unwrap();
        let store = ConnectorCredentialsStore::in_dir(temp.path().to_path_buf(), "alice");
        store.save("c", &serde_json::json!({"v":1})).unwrap();
        store.save("c", &serde_json::json!({"v":2})).unwrap();
        assert_eq!(store.load("c").unwrap().unwrap()["v"], 2);
    }
}

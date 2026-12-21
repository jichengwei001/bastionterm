use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
#[path = "hosts.rs"]
mod hosts;
pub use hosts::{export_profiles, favorite, import_profiles, mark_recent};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};
#[derive(Clone, Serialize, Deserialize)]
pub struct Profile {
    pub id: String,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub user: String,
    #[serde(default)]
    pub group: String,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub favorite: bool,
    #[serde(default)]
    pub last_used: u64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub key_path: String,
    #[serde(default, skip_serializing)]
    pub password: String,
}
impl Profile {
    fn key_file(&self) -> Result<PathBuf> {
        if let Some(rest) = self.key_path.strip_prefix("~/") {
            return Ok(dirs::home_dir().context("无法定位主目录")?.join(rest));
        }
        Ok(PathBuf::from(&self.key_path))
    }
    pub fn can_reconnect(&self) -> bool {
        if !self.password.is_empty() {
            return true;
        }
        !self.key_path.is_empty() && self.read_key().is_ok()
    }
    pub fn read_key(&self) -> Result<russh::keys::PrivateKey> {
        let path = self.key_file()?;
        let meta = fs::metadata(&path).context("找不到本机私钥或无法访问，请检查文件路径")?;
        ensure!(
            meta.is_file() && meta.len() <= 1024 * 1024,
            "请选择有效的私钥文件（最大 1 MiB）"
        );
        let passphrase = (!self.password.is_empty()).then_some(self.password.as_str());
        russh::keys::load_secret_key(path, passphrase).context("私钥读取失败，请检查私钥格式和口令")
    }
}
pub fn directory() -> Result<PathBuf> {
    let dir = std::env::var_os("BASTION_GPUI_HOME")
        .map(PathBuf::from)
        .or_else(|| dirs::data_local_dir().map(|d| d.join("BastionBridgeGPUI")))
        .context("找不到用户目录")?;
    fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(dir)
}
pub fn save(path: &Path, data: &impl Serialize) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(path.parent().context("配置目录无效")?)?;
    serde_json::to_writer_pretty(&mut file, data)?;
    file.flush()?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}
use fs2::FileExt;
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Serialize, Deserialize, Default)]
struct Profiles {
    profiles: Vec<Profile>,
    default_id: Option<String>,
}
#[derive(Serialize, Deserialize)]
struct Secret {
    host: String,
    port: u16,
    user: String,
    #[serde(default)]
    key_path: String,
    password: String,
}
struct Store {
    profiles: Profiles,
    secrets: BTreeMap<String, Secret>,
}
impl Store {
    fn listing(&self) -> Value {
        json!({
            "default_id": self.profiles.default_id,
            "profiles": self.profiles.profiles.iter().map(|p| self.public(p)).collect::<Vec<_>>()
        })
    }
    fn secret(&self, p: &Profile) -> Option<&str> {
        self.secrets
            .get(&p.id)
            .filter(|s| {
                s.host == p.host && s.port == p.port && s.user == p.user && s.key_path == p.key_path
            })
            .map(|s| s.password.as_str())
            .filter(|s| !s.is_empty())
    }
    fn public(&self, p: &Profile) -> Value {
        let mut v = serde_json::to_value(p).unwrap();
        v["has_password"] = json!(self.secret(p).is_some());
        v
    }
    fn commit(&self, dir: &Path) -> Result<()> {
        save(&dir.join("credentials.json"), &self.secrets)?;
        save(&dir.join("profiles.json"), &self.profiles)
    }
}
fn locked<T>(dir: &Path, f: impl FnOnce(&mut Store) -> Result<T>) -> Result<T> {
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join("profiles.lock"))?;
    FileExt::lock_exclusive(&lock)?;
    let path = dir.join("profiles.json");
    let credentials = dir.join("credentials.json");
    let mut store = Store {
        profiles: Profiles::default(),
        secrets: if credentials.exists() {
            serde_json::from_slice(&fs::read(credentials)?)?
        } else {
            BTreeMap::new()
        },
    };
    if path.exists() {
        let value: Value = serde_json::from_slice(&fs::read(path)?)?;
        if value.is_array() {
            // Upgrade earlier GPUI installations under the same file lock.
            for mut p in serde_json::from_value::<Vec<Profile>>(value)? {
                if !p.password.is_empty() {
                    store.secrets.insert(
                        p.id.clone(),
                        Secret {
                            host: p.host.clone(),
                            port: p.port,
                            user: p.user.clone(),
                            key_path: p.key_path.clone(),
                            password: std::mem::take(&mut p.password),
                        },
                    );
                }
                if store.profiles.default_id.is_none() {
                    store.profiles.default_id = Some(p.id.clone());
                }
                store.profiles.profiles.push(p);
            }
            store.commit(dir)?;
        } else {
            store.profiles = serde_json::from_value(value)?;
        }
    }
    f(&mut store)
}
pub fn list(dir: &Path) -> Result<Value> {
    locked(dir, |s| Ok(s.listing()))
}
pub fn find_profile(dir: &Path, id: &str, password: &str) -> Result<Option<Profile>> {
    locked(dir, |s| {
        let Some(mut p) = s.profiles.profiles.iter().find(|p| p.id == id).cloned() else {
            return Ok(None);
        };
        p.password = if password.is_empty() {
            s.secret(&p).unwrap_or("").into()
        } else {
            password.into()
        };
        Ok(Some(p))
    })
}
pub fn parse(v: &Value) -> Result<Profile> {
    let text = |k: &str| v[k].as_str().unwrap_or("").trim().to_string();
    let host = text("host");
    let host = if let Some(address) = host.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        ensure!(
            address.parse::<std::net::Ipv6Addr>().is_ok(),
            "方括号内需要 IPv6 地址"
        );
        address
    } else {
        &host
    };
    let host = host
        .parse::<std::net::Ipv6Addr>()
        .map(|ip| ip.to_string())
        .unwrap_or_else(|_| host.to_string());
    let user = text("user");
    let mut name = text("name");
    let port = match &v["port"] {
        Value::Null => 22,
        Value::String(s) => {
            let port = s
                .trim()
                .parse::<i64>()
                .context("请输入 1 到 65535 之间的整数端口")?;
            u16::try_from(port).context("端口必须在 1–65535 之间")?
        }
        n => u16::try_from(n.as_u64().context("无效端口")?).context("端口必须在 1–65535 之间")?,
    };
    let valid = |s: &str, max| {
        !s.is_empty()
            && s.len() <= max
            && !s.starts_with('-')
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
    };
    ensure!(
        valid(&host, 253) || host.parse::<std::net::Ipv6Addr>().is_ok(),
        "请输入有效的主机域名或 IP 地址"
    );
    ensure!(
        v.get("key_path").is_none_or(Value::is_string),
        "私钥路径格式无效"
    );
    let key_path = text("key_path");
    ensure!(
        key_path.is_empty()
            || (key_path.len() <= 4096
                && !key_path.contains(['\n', '\r', '\0'])
                && (key_path.starts_with("~/") || Path::new(&key_path).is_absolute())),
        "请填写本机私钥的绝对路径或以 ~/ 开头的路径"
    );
    ensure!(valid(&user, 128), "请输入有效的 SSH 账号");
    ensure!(port > 0, "端口必须在 1–65535 之间");
    if name.is_empty() {
        name = format!("{user}@{host}");
    }
    ensure!(name.chars().count() <= 120, "连接名称不能超过 120 个字符");
    ensure!(
        !name.chars().any(char::is_control),
        "连接名称不能包含控制字符"
    );
    let (group, notes, favorite) = hosts::metadata(v)?;
    let password = match v.get("password") {
        Some(value) => value.as_str().context("密码格式无效或长度超过限制")?,
        None => "",
    };
    ensure!(password.len() <= 4096, "密码格式无效或长度超过限制");
    Ok(Profile {
        id: text("id"),
        name,
        host,
        port,
        user,
        group,
        notes,
        favorite,
        last_used: 0,
        key_path,
        password: password.to_owned(),
    })
}
pub fn upsert(dir: &Path, v: &Value) -> Result<Value> {
    let mut p = parse(v)?;
    locked(dir, |s| {
        let remember = v["remember_password"] == true;
        if !p.id.is_empty() {
            let old = s
                .profiles
                .profiles
                .iter()
                .find(|old| old.id == p.id)
                .context("该连接配置已被删除，请新建")?;
            if old.host == p.host && old.port == p.port && old.user == p.user {
                p.last_used = old.last_used;
            }
            // Older clients only send connection fields. Keep the directory intact.
            if v.get("group").is_none() {
                p.group.clone_from(&old.group);
            }
            if v.get("notes").is_none() {
                p.notes.clone_from(&old.notes);
            }
            if v.get("favorite").is_none() {
                p.favorite = old.favorite;
            }
            ensure!(
                !remember
                    || !p.password.is_empty()
                    || s.secret(old).is_none()
                    || s.secret(&p).is_some(),
                "主机、端口、账号或私钥已改变，请重新输入凭据或取消保存凭据"
            );
        } else {
            p.id = uuid::Uuid::new_v4().simple().to_string();
        }
        if !remember {
            s.secrets.remove(&p.id);
        } else if !p.password.is_empty() {
            s.secrets.insert(
                p.id.clone(),
                Secret {
                    host: p.host.clone(),
                    port: p.port,
                    user: p.user.clone(),
                    key_path: p.key_path.clone(),
                    password: std::mem::take(&mut p.password),
                },
            );
        }
        s.profiles.profiles.retain(|old| old.id != p.id);
        s.profiles.default_id = Some(p.id.clone());
        let public = s.public(&p);
        s.profiles.profiles.push(p);
        s.commit(dir)?;
        Ok(public)
    })
}
pub fn delete(dir: &Path, id: &str) -> Result<Value> {
    locked(dir, |s| {
        ensure!(
            s.profiles.profiles.iter().any(|p| p.id == id),
            "连接配置不存在"
        );
        s.profiles.profiles.retain(|p| p.id != id);
        s.secrets.remove(id);
        if s.profiles.default_id.as_deref() == Some(id) {
            s.profiles.default_id = s.profiles.profiles.first().map(|p| p.id.clone());
        }
        s.commit(dir)?;
        let mut result = s.listing();
        result["deleted"] = json!(true);
        Ok(result)
    })
}

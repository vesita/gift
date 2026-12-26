//! 手动会话只认控制目录内已发布的完整文件，忽略中断留下的暂存文件。
use rustix::fs::{AtFlags, FileType, Mode, OFlags, open, openat, statat};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    fs::File,
    io::{Read, Write},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

const NAME: &str = "tui-session.json";
const VERSION: u32 = 1;
const LIMIT: usize = 1024 * 1024;
const TOO_LARGE: &str = "会话文件超过 1 MiB";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Session<T> {
    schema_version: u32,
    root: PathBuf,
    data: T,
}

struct Store {
    root: PathBuf,
    dir: File,
}

fn failed(error: impl std::fmt::Display) -> String {
    format!("无法读写 .gift/{NAME}，{error}")
}

impl Store {
    fn open(root: &Path) -> Result<Self, String> {
        let path = root.canonicalize().map_err(failed)?;
        if root != path {
            return Err("控制根必须为不含符号链接的绝对路径".into());
        }
        let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::DIRECTORY;
        let parent = open(&path, flags, Mode::empty()).map_err(failed)?;
        let dir = File::from(openat(parent, ".gift", flags, Mode::empty()).map_err(failed)?);
        Ok(Self { root: path, dir })
    }

    fn read<T: DeserializeOwned>(&self) -> Result<Option<T>, String> {
        match statat(&self.dir, NAME, AtFlags::SYMLINK_NOFOLLOW) {
            Err(rustix::io::Errno::NOENT) => return Ok(None),
            Err(e) => return Err(failed(e)),
            Ok(stat) if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile => {
                return Err("会话路径必须指向普通文件".into());
            }
            Ok(_) => {}
        }
        let flags =
            OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY;
        let file = File::from(openat(&self.dir, NAME, flags, Mode::empty()).map_err(failed)?);
        let meta = file.metadata().map_err(failed)?;
        if !meta.is_file() || meta.nlink() != 1 || meta.mode() & 0o7777 != 0o600 {
            return Err("会话必须是权限为 0600 的独立普通文件".into());
        }
        if meta.len() > LIMIT as u64 {
            return Err(TOO_LARGE.into());
        }
        let mut bytes = Vec::new();
        file.take(LIMIT as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(failed)?;
        if bytes.len() > LIMIT {
            return Err(TOO_LARGE.into());
        }
        let session: Session<T> =
            serde_json::from_slice(&bytes).map_err(|e| format!("会话为空或已损坏，{e}"))?;
        if session.schema_version != VERSION {
            return Err(format!("不支持会话版本 {}", session.schema_version));
        }
        if session.root.as_os_str() != self.root.as_os_str() {
            return Err("会话不属于当前控制目录".into());
        }
        Ok(Some(session.data))
    }

    fn publish(&self, bytes: &[u8]) -> Result<(), String> {
        // 在 Linux 上通过打开的目录描述符固定暂存及发布位置。
        #[cfg(target_os = "linux")]
        let dir = {
            use std::os::fd::AsRawFd;
            PathBuf::from(format!("/proc/self/fd/{}", self.dir.as_raw_fd()))
        };
        #[cfg(not(target_os = "linux"))]
        let dir = self.root.join(".gift");
        let mut tmp = tempfile::Builder::new()
            .prefix(".tui-session-")
            .tempfile_in(&dir)
            .map_err(failed)?;
        rustix::fs::fchmod(tmp.as_file(), Mode::RUSR | Mode::WUSR).map_err(failed)?;
        #[cfg(test)]
        interrupt("created");
        tmp.write_all(bytes).map_err(failed)?;
        tmp.as_file().sync_all().map_err(failed)?;
        self.dir.sync_all().map_err(failed)?;
        #[cfg(test)]
        interrupt("synced");
        let actual = self.root.join(".gift").symlink_metadata().map_err(failed)?;
        let expected = self.dir.metadata().map_err(failed)?;
        if !actual.is_dir() || (actual.dev(), actual.ino()) != (expected.dev(), expected.ino()) {
            return Err("保存期间控制目录已变化，请重新打开工作区".into());
        }
        // 发布前重新验证旧信封，损坏现场留给用户处理。
        self.read::<serde_json::Value>()?;
        tmp.persist(dir.join(NAME)).map_err(|e| failed(e.error))?;
        #[cfg(test)]
        interrupt("published");
        self.dir
            .sync_all()
            .map_err(|e| format!("会话已替换，但目录刷盘失败，{e}"))
    }
}

pub(super) fn save<T: Serialize>(root: &Path, data: &T) -> Result<(), String> {
    let store = Store::open(root)?;
    let bytes = serde_json::to_vec(&Session {
        schema_version: VERSION,
        root: store.root.clone(),
        data,
    })
    .map_err(failed)?;
    if bytes.len() > LIMIT {
        return Err(TOO_LARGE.into());
    }
    store.publish(&bytes)
}

pub(super) fn load<T: DeserializeOwned>(root: &Path) -> Result<Option<T>, String> {
    Store::open(root)?.read()
}

#[cfg(test)]
fn interrupt(stage: &str) {
    if std::env::var("GIFT_TEST_SESSION_STAGE").as_deref() == Ok(stage) {
        std::process::Command::new("kill")
            .arg("-9")
            .arg(std::process::id().to_string())
            .status()
            .unwrap();
        panic!("无法模拟硬中断");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        os::unix::{
            fs::{PermissionsExt, symlink},
            process::ExitStatusExt,
        },
        process::Command,
    };
    use tempfile::{TempDir, tempdir};
    fn setup() -> (TempDir, PathBuf, PathBuf) {
        let tmp = tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        fs::create_dir(root.join(".gift")).unwrap();
        let file = root.join(".gift").join(NAME);
        (tmp, root, file)
    }
    #[test]
    fn private_atomic_roundtrip_and_invalid_data() {
        let (_tmp, root, file) = setup();
        assert_eq!(load::<String>(&root).unwrap(), None);
        save(&root, &"中文").unwrap();
        assert_eq!(fs::metadata(&file).unwrap().mode() & 0o777, 0o600);
        assert_eq!(load::<String>(&root).unwrap().as_deref(), Some("中文"));
        let bytes = fs::read(&file).unwrap();
        assert!(save(&root, &"x".repeat(LIMIT)).is_err());
        assert_eq!(fs::read(&file).unwrap(), bytes);
        let text = String::from_utf8(bytes).unwrap();
        for input in [
            String::new(),
            "{".into(),
            "{}".into(),
            text.replace("version\":1", "version\":2"),
            text.replace(root.to_str().unwrap(), "/foreign"),
            "z".repeat(LIMIT + 1),
        ] {
            fs::write(&file, &input).unwrap();
            assert!(load::<String>(&root).is_err());
            assert!(save(&root, &"next").is_err());
            assert_eq!(fs::read(&file).unwrap(), input.as_bytes());
        }
        assert_eq!(fs::read_dir(root.join(".gift")).unwrap().count(), 1);
    }
    #[test]
    fn refuses_links_permissions_and_special_files() {
        let (_tmp, root, file) = setup();
        let other = root.join("other");
        save(&root, &"original").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
        let reject = || {
            assert!(load::<String>(&root).is_err());
            assert!(save(&root, &"next").is_err());
        };
        reject();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        fs::hard_link(&file, &other).unwrap();
        reject();
        fs::remove_file(&file).unwrap();
        symlink(&other, &file).unwrap();
        reject();
        fs::remove_file(&file).unwrap();
        rustix::fs::mkfifoat(rustix::fs::CWD, &file, Mode::RUSR).unwrap();
        reject();
        let target = root.join("dir");
        fs::rename(root.join(".gift"), &target).unwrap();
        symlink(&target, root.join(".gift")).unwrap();
        reject();
        assert!(fs::read_to_string(other).unwrap().contains("original"));
    }
    #[test]
    fn hard_interrupts_leave_complete_old_or_new_session() {
        if let Some(path) = std::env::var_os("GIFT_TEST_SESSION_CHILD") {
            save(Path::new(&path), &"new").unwrap();
            return;
        }
        let (_tmp, root, file) = setup();
        let start = std::time::Instant::now();
        save(&root, &"old").unwrap();
        eprintln!("baseline {:?}", start.elapsed());
        let original = fs::read(&file).unwrap();
        for stage in ["created", "synced", "published"] {
            let child = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "session::tests::hard_interrupts_leave_complete_old_or_new_session",
                ])
                .env("GIFT_TEST_SESSION_CHILD", &root)
                .env("GIFT_TEST_SESSION_STAGE", stage)
                .output()
                .unwrap();
            assert_eq!(child.status.signal(), Some(9));
            let value = load::<String>(&root).unwrap().unwrap();
            eprintln!("{stage}: {value}");
            if stage == "published" {
                assert_eq!(value, "new");
            } else {
                assert_eq!(fs::read(&file).unwrap(), original);
            }
        }
        save(&root, &"recovered").unwrap();
        assert_eq!(load::<String>(&root).unwrap().unwrap(), "recovered");
    }
}

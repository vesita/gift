//! 控制目录清单与对外展示的数据模型。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{GiftError, GiftResult};

pub const STATE_DIR: &str = ".gift";
pub const MANIFEST_NAME: &str = "projects.toml";
pub const MANIFEST_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Ownership {
    /// 只登记现有仓库；工具不移动、不删除原仓库。
    Adopted,
    /// 工具 clone 到控制目录的 projects/<id>；移除登记也不自动删除仓库。
    Managed,
}

impl Ownership {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Adopted => "adopted",
            Self::Managed => "managed",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectEntry {
    /// adopted 通常是绝对路径；managed 是控制目录下的相对路径。
    pub path: PathBuf,
    pub ownership: Ownership,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<String>,
    pub default_branch: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_root: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Manifest {
    pub version: u32,
    #[serde(default)]
    pub projects: BTreeMap<String, ProjectEntry>,
}

impl Default for Manifest {
    fn default() -> Self {
        Self {
            version: MANIFEST_VERSION,
            projects: BTreeMap::new(),
        }
    }
}

impl Manifest {
    pub fn load(path: &Path) -> GiftResult<Self> {
        let text = std::fs::read_to_string(path).map_err(|e| GiftError::io(path, e))?;
        let manifest: Self =
            toml::from_str(&text).map_err(|e| GiftError::Manifest(e.to_string()))?;
        if manifest.version != MANIFEST_VERSION {
            return Err(GiftError::Manifest(format!(
                "不支持的清单版本 {}（当前支持 {}）",
                manifest.version, MANIFEST_VERSION
            )));
        }
        Ok(manifest)
    }

    pub fn save(&self, path: &Path) -> GiftResult<()> {
        let text = toml::to_string_pretty(self)
            .map_err(|e| GiftError::Manifest(format!("无法序列化清单：{e}")))?;
        let parent = path
            .parent()
            .ok_or_else(|| GiftError::Other(format!("清单路径没有父目录：{}", path.display())))?;
        std::fs::create_dir_all(parent).map_err(|e| GiftError::io(parent, e))?;
        let mut temp =
            tempfile::NamedTempFile::new_in(parent).map_err(|e| GiftError::io(parent, e))?;
        std::io::Write::write_all(&mut temp, text.as_bytes())
            .map_err(|e| GiftError::io(temp.path(), e))?;
        temp.as_file()
            .sync_all()
            .map_err(|e| GiftError::io(temp.path(), e))?;
        temp.persist(path)
            .map_err(|e| GiftError::io(path, e.error))?;
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ProjectSummary {
    pub id: String,
    pub path: PathBuf,
    pub ownership: Ownership,
    pub remote: Option<String>,
    pub default_branch: String,
    pub worktree_root: PathBuf,
}

#[derive(Debug, Clone, Serialize)]
pub struct WorktreeInfo {
    pub path: PathBuf,
    pub branch: Option<String>,
    pub head: Option<String>,
    pub detached: bool,
    pub bare: bool,
    pub locked: bool,
    pub prunable: bool,
    /// 项目的主检出（通常是 projects/<id> 或 adopted 的仓库根）。
    pub primary: bool,
    /// 只有位于项目 worktree_root 下的工作树才由本工具管理。
    pub managed: bool,
    /// None 表示无法取得状态（例如 bare 或 prunable 工作树）。
    pub dirty: Option<bool>,
    pub operation_in_progress: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProjectStatus {
    pub project: ProjectSummary,
    pub worktrees: Vec<WorktreeInfo>,
}

#[derive(Debug, Clone, Serialize)]
pub struct InitResult {
    pub root: PathBuf,
    pub manifest_path: PathBuf,
}

#[derive(Debug, Clone, Serialize)]
pub struct MigrateResult {
    pub id: String,
    pub source: PathBuf,
    pub destination: PathBuf,
    pub dry_run: bool,
    pub moved: bool,
    pub ownership_before: Ownership,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ProjectOptions {
    pub name: Option<String>,
    pub remote: Option<String>,
    pub default_branch: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct WorktreeAddOptions {
    pub new_branch: bool,
    pub from: Option<String>,
}

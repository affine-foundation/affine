#![allow(dead_code)]

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct Paths {
    pub repo_root: PathBuf,
    pub xtask_dir: PathBuf,
    pub deps_manifest: PathBuf,
    pub affine_tools_dir: PathBuf,
    pub zxfl_src_dir: PathBuf,
    pub nucleus_dir: PathBuf,
    pub scripts_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub config_file: PathBuf,
    pub zxfl_build_dir: PathBuf,
    pub dist_dir: PathBuf,
}

impl Paths {
    pub fn discover() -> Result<Self> {
        let xtask_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let repo_root = xtask_dir
            .parent()
            .context("xtask must sit directly under repo root")?
            .to_path_buf();

        let affine_tools_dir = repo_root.join("deps").join("affine-tools");
        let zxfl_src_dir = affine_tools_dir.join("zxfl");
        let nucleus_dir = repo_root.join("nucleus");
        let scripts_dir = nucleus_dir.join("scripts");
        let cache_dir = xtask_dir.join(".cache");

        Ok(Self {
            deps_manifest: xtask_dir.join("deps.toml"),
            config_file: cache_dir.join("config.toml"),
            zxfl_build_dir: cache_dir.join("zxfl"),
            dist_dir: cache_dir.join("dist"),
            repo_root,
            xtask_dir,
            affine_tools_dir,
            zxfl_src_dir,
            nucleus_dir,
            scripts_dir,
            cache_dir,
        })
    }

    pub fn ensure_cache_dirs(&self) -> Result<()> {
        for dir in [&self.cache_dir, &self.zxfl_build_dir, &self.dist_dir] {
            std::fs::create_dir_all(dir)
                .with_context(|| format!("failed to create {}", dir.display()))?;
        }
        Ok(())
    }
}

pub fn ensure_parent_dir(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create {}", parent.display()))?;
    }
    Ok(())
}

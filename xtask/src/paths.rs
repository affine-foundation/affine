#![allow(dead_code)]

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct Paths {
    pub repo_root: PathBuf,
    pub xtask_dir: PathBuf,
    pub nucleus_dir: PathBuf,
    pub scripts_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub config_file: PathBuf,
    pub ipl_build_dir: PathBuf,
    pub dist_dir: PathBuf,
}

impl Paths {
    pub fn discover() -> Result<Self> {
        let xtask_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let repo_root = xtask_dir
            .parent()
            .context("xtask must sit directly under repo root")?
            .to_path_buf();

        let nucleus_dir = repo_root.join("nucleus");
        let scripts_dir = nucleus_dir.join("scripts");
        let cache_dir = xtask_dir.join(".cache");

        let config_file = std::env::var_os("AFFINE_TOOL_CONFIG")
            .map_or_else(|| Ok(cache_dir.join("config.toml")), std::path::absolute)?;

        Ok(Self {
            config_file,
            ipl_build_dir: cache_dir.join("ipl"),
            dist_dir: cache_dir.join("dist"),
            repo_root,
            xtask_dir,
            nucleus_dir,
            scripts_dir,
            cache_dir,
        })
    }

    pub fn ensure_cache_dirs(&self) -> Result<()> {
        for dir in [&self.cache_dir, &self.ipl_build_dir, &self.dist_dir] {
            std::fs::create_dir_all(dir)
                .with_context(|| format!("failed to create {}", dir.display()))?;
        }
        Ok(())
    }
}

pub fn ensure_parent_dir(path: &Path) -> Result<()> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create {}", parent.display()))?;
    }
    Ok(())
}

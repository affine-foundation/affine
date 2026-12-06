use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    io::Write,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct UserConfig {
    pub nucleus: NucleusConfig,
    pub dasd: DasdConfig,
    pub docs: DocsConfig,
    pub tools: ToolPaths,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ToolPaths {
    pub dasdinit: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DocsConfig {
    pub sphinx_path: String,
}

impl Default for DocsConfig {
    fn default() -> Self {
        Self {
            sphinx_path: "sphinx-build".into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct NucleusConfig {
    pub release: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DasdConfig {
    pub dasdload_path: String, // "dasdload" or explicit path
    pub hercules_path: String, // "hercules" or explicit path
    pub compression: String,   // none | z | bz2
    pub lfs: bool,             // pass -lfs
    pub msg_level: u8,         // 0..=5
    pub image_name: String,    // output file in dist/, e.g. sysres.cckd
}

impl Default for DasdConfig {
    fn default() -> Self {
        Self {
            dasdload_path: "dasdload64".into(),
            hercules_path: "hercules".into(),
            compression: "z".into(),
            lfs: false,
            msg_level: 2,
            image_name: "sysres.cckd".into(),
        }
    }
}

impl DasdConfig {
    pub fn dasdload(&self) -> Result<PathBuf> {
        crate::tools::find_in_path(&self.dasdload_path)
            .or_else(|| {
                (self.dasdload_path == "dasdload64")
                    .then(|| crate::tools::find_in_path("dasdload"))
                    .flatten()
            })
            .with_context(|| format!("locate dasdload executable {}", self.dasdload_path))
    }

    pub fn hercules(&self) -> Result<PathBuf> {
        crate::tools::find_in_path(&self.hercules_path)
            .with_context(|| format!("locate Hercules executable {}", self.hercules_path))
    }
}

impl UserConfig {
    pub fn load_or_default(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = std::fs::read_to_string(path)
            .with_context(|| format!("failed to read {}", path.display()))?;
        toml::from_str(&raw).with_context(|| format!("failed to parse {}", path.display()))
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        crate::paths::ensure_parent_dir(path)?;
        let mut document = match std::fs::read_to_string(path) {
            Ok(raw) => toml::from_str::<toml::Table>(&raw)
                .with_context(|| format!("failed to parse {}", path.display()))?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => toml::Table::new(),
            Err(error) => {
                return Err(error).with_context(|| format!("failed to read {}", path.display()));
            }
        };
        for (key, value) in toml::Table::try_from(self)? {
            if let Some(existing) = document.get_mut(&key).and_then(toml::Value::as_table_mut)
                && let Some(fields) = value.as_table()
            {
                existing.extend(fields.clone());
            } else {
                document.insert(key, value);
            }
        }
        let parent = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let mut output = tempfile::NamedTempFile::new_in(parent)?;
        output.write_all(toml::to_string_pretty(&document)?.as_bytes())?;
        output
            .persist(path)
            .with_context(|| format!("failed to write {}", path.display()))?;
        Ok(())
    }

    pub fn validate(&self) -> Result<()> {
        if !["none", "z", "bz2"].contains(&self.dasd.compression.as_str()) {
            bail!("dasd.compression must be none | z | bz2");
        }
        if self.dasd.msg_level > 5 {
            bail!("dasd.msg_level must be 0..=5");
        }
        Ok(())
    }
}

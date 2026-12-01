use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct UserConfig {
    pub toolchain: ToolchainConfig,
    pub zxfl: ZxflConfig,
    pub nucleus: NucleusConfig,
    pub dasd: DasdConfig,
    pub docs: DocsConfig,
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

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ToolchainConfig {
    pub family: String,    // clang | gcc | unknown
    pub cc: String,        // clang | gcc | ...
    pub cxx: String,       // clang++ | g++ | ...
    pub version: String,   // e.g. "17"
    pub prefix: String,    // e.g. "s390x-linux-gnu"
    pub generator: String, // Ninja | Unix Makefiles
}

impl Default for ToolchainConfig {
    fn default() -> Self {
        Self {
            family: "clang".into(),
            cc: "clang".into(),
            cxx: "clang++".into(),
            version: String::new(),
            prefix: String::new(),
            generator: "Ninja".into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ZxflConfig {
    pub opt: String,         // 0, 1, 2, 3, s, z
    pub dsym: String,        // 0, 1, 2, 3
    pub march: String,       // z13, z14, z15, z16 ...
    pub dasd_serial: String, // 12-digit numeric serial
    pub nocheck: bool,
}

impl Default for ZxflConfig {
    fn default() -> Self {
        Self {
            opt: "2".into(),
            dsym: "0".into(),
            march: "z13".into(),
            dasd_serial: "001842095440".into(),
            nocheck: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct NucleusConfig {
    pub release: bool,
}

impl Default for NucleusConfig {
    fn default() -> Self {
        Self { release: false }
    }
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
        let raw = toml::to_string_pretty(self)?;
        std::fs::write(path, raw).with_context(|| format!("failed to write {}", path.display()))?;
        Ok(())
    }

    pub fn validate(&self) -> Result<()> {
        if !self.zxfl.nocheck {
            if !["clang", "gcc", "unknown"].contains(&self.toolchain.family.as_str()) {
                bail!("toolchain.family must be clang | gcc | unknown");
            }
            if !["0", "1", "2", "3", "s", "z"].contains(&self.zxfl.opt.as_str()) {
                bail!("zxfl.opt must be 0 | 1 | 2 | 3 | s | z");
            }
            if !["0", "1", "2", "3"].contains(&self.zxfl.dsym.as_str()) {
                bail!("zxfl.dsym must be 0 | 1 | 2 | 3");
            }
            if self.zxfl.dasd_serial.is_empty()
                || !self.zxfl.dasd_serial.chars().all(|c| c.is_ascii_digit())
            {
                bail!("zxfl.dasd_serial must be numeric");
            }
        }
        if !["none", "z", "bz2"].contains(&self.dasd.compression.as_str()) {
            bail!("dasd.compression must be none | z | bz2");
        }
        if self.dasd.msg_level > 5 {
            bail!("dasd.msg_level must be 0..=5");
        }
        Ok(())
    }

    pub fn resolved_compilers(&self) -> (String, String) {
        let mut cc = self.toolchain.cc.clone();
        let mut cxx = self.toolchain.cxx.clone();
        if !self.toolchain.version.is_empty() {
            cc = format!("{cc}-{}", self.toolchain.version);
            cxx = format!("{cxx}-{}", self.toolchain.version);
        }
        if !self.toolchain.prefix.is_empty() {
            cc = format!("{}-{cc}", self.toolchain.prefix);
            cxx = format!("{}-{cxx}", self.toolchain.prefix);
        }
        (cc, cxx)
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct DepsManifest {
    pub affine_tools: AffineToolsDep,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AffineToolsDep {
    pub url: String,
    pub branch: Option<String>,
    pub rev: Option<String>,
}

impl DepsManifest {
    pub fn load(path: &Path) -> Result<Self> {
        let raw = std::fs::read_to_string(path)
            .with_context(|| format!("failed to read {}", path.display()))?;
        toml::from_str(&raw).with_context(|| format!("failed to parse {}", path.display()))
    }
}

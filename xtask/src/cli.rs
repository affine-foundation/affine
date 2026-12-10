use clap::{Args, Parser, Subcommand, ValueEnum};
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "xtask", about = "Affine build & packaging orchestrator")]
pub struct Cli {
    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Subcommand)]
pub enum Commands {
    /// Find installed tools and initialize the tool settings file
    Bootstrap(BootstrapArgs),
    /// View or update the tool settings file
    Config(ConfigArgs),
    /// Build the nucleus, IPL stages or Rust root image
    Build(BuildArgs),
    /// Generate the architecture guide and Rust API documentation
    Doc(DocArgs),
    /// Stage binaries + scripts into dist/ and generate CCKD via dasdload
    Package(PackageArgs),
    /// Launch Hercules in xtask/.cache/dist/
    Run,
    /// Build and run the nucleus IPL tests in Hercules
    Test(TestArgs),
    /// Build the 3270 demo and package as bootable DASD
    Demo(DemoArgs),
    /// Inspect the nucleus message catalog and console records
    #[command(subcommand)]
    Msg(MsgCommand),
    /// Clean build/cache/deps artifacts
    Clean(CleanArgs),
}

#[derive(Args)]
pub struct DocArgs {
    /// Comma-separated components. Builds all components by default.
    #[arg(long, value_enum, value_delimiter = ',')]
    pub component: Vec<DocComponent>,
}

#[derive(Copy, Clone, ValueEnum, PartialEq, Eq)]
pub enum DocComponent {
    Architecture,
    Abi,
    Nucleus,
    User,
    Messages,
    Tools,
    Xtask,
}

#[derive(Args)]
pub struct TestArgs {
    /// Number of Hercules CPUs participating in the tests
    #[arg(long, default_value_t = 4, value_parser = clap::value_parser!(u16).range(4..))]
    pub cpus: u16,
    /// Maximum time to wait for each Hercules IPL
    #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u64).range(1..))]
    pub timeout_seconds: u64,
    /// Validate a supplied root ELF in place of running the built-in root workload
    #[arg(long, value_name = "ELF")]
    pub root_image: Option<PathBuf>,
    /// Run the staged/direct CSS comparison and force a late 3390 completion
    #[arg(long, conflicts_with = "root_image")]
    pub css_stress: bool,
    /// Measure Port IPC, both PC-ss round trips and ART versus mapped reads
    #[arg(long, conflicts_with_all = ["root_image", "css_stress", "root_authentication"])]
    pub ipc_benchmark: bool,
    /// Exercise verified IPL with signed, tampered and unsigned root images
    #[arg(long, conflicts_with_all = ["root_image", "css_stress"])]
    pub root_authentication: bool,
}

#[derive(Args, Clone)]
pub struct DemoArgs {
    /// Verify the demo through a real TN3270 session using s3270.
    #[arg(long)]
    pub test: bool,
    /// Hercules CPU count for the demonstration.
    #[arg(long, default_value_t = 4, value_parser = clap::value_parser!(u16).range(1..=256))]
    pub cpus: u16,
    /// Hex device number of the packaged 3270 terminal.
    #[arg(long, default_value = "001F", value_parser = css_address)]
    pub console_device: u16,
    /// Hex device number of the read-only demo DASD.
    #[arg(long, default_value = "0110", value_parser = css_address)]
    pub dasd_device: u16,
    /// Ed25519 private key used to sign the demo root image.
    #[arg(long, value_name = "PRIVATE_KEY")]
    pub root_key: Option<PathBuf>,
    #[command(flatten)]
    pub overrides: ConfigOverrides,
}

fn css_address(text: &str) -> Result<u16, String> {
    u16::from_str_radix(text, 16)
        .map_err(|_| format!("invalid hexadecimal CSS device number {text:?}"))
}

#[derive(Subcommand)]
pub enum MsgCommand {
    /// Validate the message catalog
    Check,
    /// Print the catalog fingerprint used by the nucleus
    Digest,
    /// Explain a message identifier
    Lookup { id: String },
    /// Decode a nucleus console record
    Parse {
        #[arg(allow_hyphen_values = true)]
        line: String,
    },
    /// List message identifiers and templates
    List {
        #[arg(long)]
        sub: Option<String>,
        #[arg(long)]
        sev: Option<char>,
    },
    /// Print the message reference as Markdown
    Docs,
}

#[derive(Args)]
pub struct BootstrapArgs {
    /// Skip interactive prompts and use detected/default settings
    #[arg(long)]
    pub non_interactive: bool,
    #[command(flatten)]
    pub overrides: ConfigOverrides,
}

#[derive(Args)]
pub struct ConfigArgs {
    /// Print current resolved configuration
    #[arg(long)]
    pub show: bool,
    /// Re-run interactive prompts
    #[arg(long)]
    pub interactive: bool,
    #[command(flatten)]
    pub overrides: ConfigOverrides,
}

#[derive(Args)]
pub struct BuildArgs {
    #[arg(long, value_enum, default_value_t = BuildTarget::All)]
    pub only: BuildTarget,
    /// Build nucleus in release mode
    #[arg(long)]
    pub release: bool,
    #[command(flatten)]
    pub overrides: ConfigOverrides,
}

#[derive(Copy, Clone, ValueEnum, PartialEq, Eq)]
pub enum BuildTarget {
    All,
    Nucleus,
    #[value(alias = "zxfl")]
    Ipl,
    Init,
    IpcBenchmark,
    Demo,
}

#[derive(Args)]
pub struct PackageArgs {
    /// Skip building before packaging
    #[arg(long)]
    pub no_build: bool,
    #[arg(long)]
    pub release: bool,
    /// Enable unsigned root execution for a local development image.
    #[arg(long, requires = "root_image", conflicts_with = "root_signature")]
    pub development: bool,
    /// Stage a static s390x ELF as ZXF.INIT
    #[arg(long, value_name = "ELF")]
    pub root_image: Option<PathBuf>,
    /// Attach a 64-byte Ed25519 signature over the exact root ELF
    #[arg(long, value_name = "SIGNATURE", requires = "root_image")]
    pub root_signature: Option<PathBuf>,
    /// Sign the exact root ELF and build a nucleus trusting its public key
    #[arg(long, value_name = "PRIVATE_KEY", requires = "root_image", conflicts_with_all = ["development", "root_signature"])]
    pub root_key: Option<PathBuf>,
    #[command(flatten)]
    pub overrides: ConfigOverrides,
}

#[derive(Args)]
pub struct CleanArgs {
    /// Wipe all of xtask/.cache/ (including config.toml)
    #[arg(long)]
    pub cache: bool,
    /// Also remove deps/
    #[arg(long)]
    pub deps: bool,
}

#[derive(Args, Clone, Default)]
pub struct ConfigOverrides {
    #[arg(long)]
    pub dasdload: Option<String>,
    #[arg(long)]
    pub hercules: Option<String>,
    #[arg(long)]
    pub dasdinit: Option<String>,
    #[arg(long)]
    pub objcopy: Option<String>,
    #[arg(long)]
    pub compression: Option<String>,
    #[arg(long)]
    pub image_name: Option<String>,
}

impl ConfigOverrides {
    pub fn apply_to(&self, cfg: &mut crate::config::UserConfig) {
        if let Some(v) = &self.dasdload {
            cfg.dasd.dasdload_path = v.clone();
        }
        if let Some(v) = &self.hercules {
            cfg.dasd.hercules_path = v.clone();
        }
        if let Some(v) = &self.dasdinit {
            cfg.tools.dasdinit = Some(v.clone());
        }
        if let Some(v) = &self.compression {
            cfg.dasd.compression = v.clone();
        }
        if let Some(v) = &self.image_name {
            cfg.dasd.image_name = v.clone();
        }
    }
}

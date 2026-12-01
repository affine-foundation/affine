mod cli;
mod cmake;
mod config;
mod ops;
mod paths;
mod tools;

use anyhow::Result;
use clap::Parser;
use cli::{Cli, Commands};
use config::UserConfig;
use paths::Paths;

fn main() -> Result<()> {
    let cli = Cli::parse();
    let paths = Paths::discover()?;

    match cli.command {
        Commands::Bootstrap(args) => ops::bootstrap::run(&paths, &args),
        Commands::Config(args) => {
            let mut cfg = UserConfig::load_or_default(&paths.config_file)?;
            if args.interactive {
                ops::bootstrap::prompt_user(&mut cfg)?;
            }
            args.overrides.apply_to(&mut cfg);
            cfg.validate()?;
            if !args.show || args.interactive {
                cfg.save(&paths.config_file)?;
            }
            if args.show || !args.interactive {
                println!("{}", toml::to_string_pretty(&cfg)?);
            }
            Ok(())
        }
        Commands::Build(args) => {
            ops::build::run(&paths, &args)?;
            Ok(())
        }
        Commands::Package(args) => ops::package::run(&paths, &args),
        Commands::Doc(args) => ops::doc::run(&paths, &args),
        Commands::Run => ops::run::run(&paths),
        Commands::Test(args) => ops::test::run(&paths, &args),
        Commands::Demo(args) => ops::demo::run(&paths, &args),
        Commands::Msg(command) => ops::msg::run(&paths, command),
        Commands::Clean(args) => ops::clean::run(&paths, &args),
    }
}

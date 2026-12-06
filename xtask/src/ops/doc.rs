use super::build::{DEFAULT_DEMO_DEVICES, build_rust_binary, with_demo_environment};
use crate::{
    cli::{DocArgs, DocComponent},
    config::UserConfig,
    paths::Paths,
    tools::{find_in_path, run_checked},
};
use anyhow::{Context, Result};
use std::{fs, path::Path, process::Command};

const ZARCH: &str = "s390x-unknown-none-softfloat";
const COMPONENTS: [DocComponent; 7] = [
    DocComponent::Architecture,
    DocComponent::Abi,
    DocComponent::Nucleus,
    DocComponent::User,
    DocComponent::Messages,
    DocComponent::Tools,
    DocComponent::Xtask,
];

pub fn run(paths: &Paths, args: &DocArgs) -> Result<()> {
    fs::create_dir_all(&paths.cache_dir)?;
    let staging = tempfile::tempdir_in(&paths.cache_dir)?;
    let site = staging.path().join("site");
    fs::create_dir(&site)?;
    let target = staging.path().join("target");
    let mut architecture = "";
    let mut api_links = String::new();

    for component in COMPONENTS {
        if !args.component.is_empty() && !args.component.contains(&component) {
            continue;
        }
        use DocComponent::*;
        match component {
            Architecture => {
                let config = UserConfig::load_or_default(&paths.config_file)?;
                let sphinx = find_in_path(&config.docs.sphinx_path).with_context(|| {
                    format!(
                        "Sphinx executable `{}` was not found. Install Sphinx or set docs.sphinx_path in {}",
                        config.docs.sphinx_path,
                        paths.config_file.display()
                    )
                })?;
                let destination = site.join("architecture");
                run_checked(
                    Command::new(sphinx)
                        .args(["-b", "html", "-W", "-d"])
                        .arg(staging.path().join("doctrees"))
                        .arg(paths.repo_root.join("docs/architecture"))
                        .arg(destination),
                    "build the architecture guide",
                )?;
                architecture = include_str!("doc/architecture.html");
            }
            Abi => {
                run_checked(
                    rustdoc_command(paths, &target, "xtask", false, &[])
                        .args(["--package", "affine-uf"]),
                    "document the shared ABI",
                )?;
                link(
                    &mut api_links,
                    "api/host/affine_uf/index.html",
                    "Kernel interface",
                );
            }
            Nucleus => {
                rustdoc(paths, &target, "nucleus", true, &[])?;
                link(
                    &mut api_links,
                    "api/s390x/affine/index.html",
                    "Nucleus internals",
                );
            }
            User => user_docs(paths, &target, &mut api_links)?,
            Messages => {
                rustdoc(paths, &target, "nucleus/messages", false, &[])?;
                link(
                    &mut api_links,
                    "api/host/affine_messages/index.html",
                    "Message catalog",
                );
            }
            Tools => {
                rustdoc(paths, &target, "nucleus/messages/generator", false, &[])?;
                link(
                    &mut api_links,
                    "api/host/affine_msg_catalog/index.html",
                    "Catalog generator",
                );
            }
            Xtask => {
                rustdoc(paths, &target, "xtask", false, &[])?;
                link(&mut api_links, "api/host/xtask/index.html", "Build tooling");
            }
        }
    }
    for (source, name) in [
        (target.join("doc"), "host"),
        (target.join(ZARCH).join("doc"), "s390x"),
    ] {
        if source.is_dir() {
            fs::create_dir_all(site.join("api"))?;
            fs::rename(source, site.join("api").join(name))?;
        }
    }
    let api = if api_links.is_empty() {
        String::new()
    } else {
        format!(
            "<nav aria-labelledby=\"api-title\">\n<h2 id=\"api-title\">Rust API reference</h2>\n\
             <ul class=\"api-links\">\n{api_links}</ul>\n</nav>"
        )
    };
    let index = include_str!("doc/index.html")
        .replace("<!-- architecture -->", architecture)
        .replace("<!-- api -->", &api);
    fs::write(site.join("index.html"), index)?;
    fs::write(site.join(".nojekyll"), "")?;

    let output = paths.cache_dir.join("docs");
    let publish_lock = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(paths.cache_dir.join("docs.lock"))?;
    publish_lock.lock().context("lock documentation output")?;
    // Move the previous site aside only after every selected build succeeds.
    let previous = staging.path().join("previous");
    let replace = match fs::rename(&output, &previous) {
        Ok(()) => true,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => return Err(error).context("move the previous documentation site"),
    };
    if let Err(error) = fs::rename(&site, &output) {
        if replace && let Err(restore) = fs::rename(&previous, &output) {
            let kept = staging.keep();
            anyhow::bail!(
                "could not publish documentation ({error}) or restore the previous site ({restore}). The previous site is in {}",
                kept.join("previous").display()
            );
        }
        return Err(error).context("publish the documentation site");
    }
    println!(
        "Documentation generated at {}",
        output.join("index.html").display()
    );
    Ok(())
}

fn user_docs(paths: &Paths, target: &Path, index: &mut String) -> Result<()> {
    run_checked(
        rustdoc_command(paths, target, "user/init", true, &[]).args(["--package", "affine-uf"]),
        "document the userspace library",
    )?;
    let init = paths.repo_root.join("user/init");
    let child = build_rust_binary(&init, "affine-child", true, None, Some(target), &[])?;
    let dasd = build_rust_binary(&init, "affine-dasd", true, None, Some(target), &[])?;
    rustdoc(
        paths,
        target,
        "user/init",
        true,
        &[("AFFINE_CHILD_IMAGE", &child), ("AFFINE_DASD_IMAGE", &dasd)],
    )?;
    for (crate_name, title) in [
        ("affine_uf", "Userspace library"),
        ("affine_init", "Root task"),
        ("affine_child", "Child task"),
        ("affine_dasd", "DASD service"),
    ] {
        link(index, &format!("api/s390x/{crate_name}/index.html"), title);
    }
    let demo = paths.repo_root.join("user/demo");
    if demo.join("Cargo.toml").is_file() {
        with_demo_environment(
            paths,
            DEFAULT_DEMO_DEVICES,
            None,
            Some(target),
            &dasd,
            |_, environment| {
                // The helper library and supervisor binary share a crate name.
                run_checked(
                    rustdoc_command(paths, target, "user/demo", true, environment).arg("--bins"),
                    "document the 3270 demo binaries",
                )
            },
        )?;
        link(index, "api/s390x/affine_demo/index.html", "3270 supervisor");
        link(
            index,
            "api/s390x/affine_terminal/index.html",
            "3270 terminal",
        );
    }
    Ok(())
}

fn rustdoc(
    paths: &Paths,
    target: &Path,
    component: &str,
    zarch: bool,
    environment: &[(&str, &Path)],
) -> Result<()> {
    run_checked(
        &mut rustdoc_command(paths, target, component, zarch, environment),
        &format!("document {component}"),
    )
}

fn rustdoc_command(
    paths: &Paths,
    target: &Path,
    component: &str,
    zarch: bool,
    environment: &[(&str, &Path)],
) -> Command {
    let mut cmd = Command::new("cargo");
    let directory = paths.repo_root.join(component);
    // Host documentation must use the host configuration even for crates
    // located below nucleus/.cargo, which selects the guest target.
    cmd.current_dir(if zarch { &directory } else { &paths.repo_root })
        .args([
            "doc",
            "--no-deps",
            "--document-private-items",
            "--target-dir",
        ])
        .arg(target)
        .arg("--manifest-path")
        .arg(directory.join("Cargo.toml"))
        .envs(environment.iter().copied());
    if zarch {
        cmd.args(["--target", ZARCH]);
    }
    cmd
}

fn link(index: &mut String, path: &str, title: &str) {
    index.push_str(&format!("<li><a href=\"{path}\">{title}</a></li>\n"));
}

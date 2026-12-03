mod app;
mod cache;
mod catalog;
mod install;
mod live;
mod mode;
mod preview;

use std::io::{self, IsTerminal};

use clap::Parser;
use color_eyre::eyre::{Result, bail};

/// Browse awesome-design-md and install a DESIGN.md in the current directory.
#[derive(Debug, Parser)]
#[command(
    name = "design",
    version,
    after_help = "Examples:\n  design                     Open the interactive picker\n  design --list              List available design names\n  design anthropic           Install a design by name\n  design --refresh           Reindex before browsing\n  design anthropic --force   Replace an existing DESIGN.md\n\nSource: https://github.com/VoltAgent/awesome-design-md"
)]
struct Args {
    /// Install this design directly, without opening the picker
    #[arg(conflicts_with = "list")]
    name: Option<String>,
    /// Print available design names, one per line
    #[arg(long)]
    list: bool,
    /// Recheck GitHub now instead of using the 24-hour catalogue cache
    #[arg(long)]
    refresh: bool,
    /// Generate preview.html and open it in a right-hand terminal-browser pane (no install)
    #[arg(long, requires = "name", conflicts_with_all = ["list", "force"])]
    preview: bool,
    /// Replace an existing regular DESIGN.md (direct install only)
    #[arg(long, requires = "name", conflicts_with = "list")]
    force: bool,
}

fn main() -> Result<()> {
    color_eyre::install()?;
    let args = Args::parse();
    let source = catalog::Source::new()?;
    let destination = std::env::current_dir()?.join("DESIGN.md");
    if args.list || args.name.is_some() {
        let loaded = source.catalog(args.refresh)?;
        eprintln!("{}", loaded.notice);
        if args.list {
            use std::io::Write;
            let mut output = io::BufWriter::new(io::stdout().lock());
            for design in loaded.catalog.designs {
                if let Err(error) = writeln!(output, "{}", design.slug) {
                    if error.kind() == io::ErrorKind::BrokenPipe {
                        return Ok(());
                    }
                    return Err(error.into());
                }
            }
            if let Err(error) = output.flush()
                && error.kind() != io::ErrorKind::BrokenPipe
            {
                return Err(error.into());
            }
        } else if let Some(name) = args.name {
            let design = loaded
                .catalog
                .designs
                .iter()
                .find(|d| d.slug.eq_ignore_ascii_case(&name))
                .ok_or_else(|| {
                    color_eyre::eyre::eyre!(
                        "Unknown design '{name}'. Run `design --list` to see available names."
                    )
                })?;
            if args.preview {
                let contents = source.document(&loaded.catalog.revision, design)?;
                let path = preview::write(
                    &destination.with_file_name("preview.html"),
                    &design.slug,
                    &contents,
                )?;
                println!("Preview saved → {}", path.display());
                preview::open(&path)?;
                return Ok(());
            }
            if install::exists(&destination)? && !args.force {
                bail!(
                    "{} already exists; use --force to replace it",
                    destination.display()
                );
            }
            let contents = source.document(&loaded.catalog.revision, design)?;
            install::write(&destination, &contents, args.force)?;
            println!("Installed {} → {}", design.slug, destination.display());
        }
        return Ok(());
    }
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        bail!(
            "The picker needs an interactive terminal. Use `design --list` or `design <name>` instead."
        );
    }
    let mut app = app::App::new(source, destination, args.refresh);
    let installed = ratatui::run(|terminal| app.run(terminal))?;
    if let Some(name) = installed {
        println!("Installed {name} → {}", app.destination.display());
    }
    Ok(())
}

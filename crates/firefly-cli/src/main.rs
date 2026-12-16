use clap::Parser;

#[derive(Debug, Parser)]
#[command(
    name = "firefly",
    version = firefly_core::VERSION,
    about = "Firefly (萤火) — Lightweight local multi-site AI proxy CLI"
)]
struct Cli {}

fn main() -> anyhow::Result<()> {
    let _cli = Cli::parse();
    let _ = firefly_plugins::VERSION;
    println!("firefly {}", firefly_core::VERSION);
    Ok(())
}

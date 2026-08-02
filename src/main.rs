mod cli;
mod client;
mod core;
mod host;
mod protocol;

#[cfg(feature = "gui")]
mod gui;

#[cfg(test)]
mod e2e_tests;

fn main() {
    use clap::Parser;
    let cli = cli::Cli::parse();
    if let Err(e) = cli::run(cli) {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

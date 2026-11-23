use clap::Parser;

fn main() {
    let cli = bonsai::cli::Cli::parse();
    std::process::exit(bonsai::cli::run(cli));
}

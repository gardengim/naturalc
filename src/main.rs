mod cli;
mod diag;
mod error;
mod frontend;
mod hir;
mod link;
mod lower;

use clap::Parser;
use cli::Args;

fn main() {
    let args = Args::parse();

    if args.verbose {
        eprintln!("naturalc: {args:?}");
    }

    eprintln!("naturalc: compilation pipeline not yet implemented (see tasks/plan.md)");
    std::process::exit(1);
}

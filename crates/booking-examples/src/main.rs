use booking_examples::{Vertical, run};
use std::process::ExitCode;

#[tokio::main]
async fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let first = args.next();
    if args.next().is_some() {
        eprintln!("error: expected exactly one argument");
        print_usage();
        return ExitCode::from(2);
    }
    let targets: Vec<Vertical> = match first.as_deref() {
        Some("-h" | "--help") => {
            print_usage();
            return ExitCode::SUCCESS;
        }
        Some("all") => Vertical::ALL.to_vec(),
        Some(other) => match other.parse::<Vertical>() {
            Ok(vertical) => vec![vertical],
            Err(error) => {
                eprintln!("error: {error}");
                print_usage();
                return ExitCode::from(2);
            }
        },
        None => {
            print_usage();
            return ExitCode::from(2);
        }
    };

    for (index, vertical) in targets.iter().enumerate() {
        if index > 0 {
            println!();
        }
        match run(*vertical).await {
            Ok(report) => print!("{}", report.render()),
            Err(error) => {
                eprintln!("error running {vertical}: {error}");
                return ExitCode::FAILURE;
            }
        }
    }
    ExitCode::SUCCESS
}

fn print_usage() {
    eprintln!("Usage: booking-examples <hotel|salon|restaurant|court|rental|all>");
    eprintln!();
    eprintln!("Runs the deterministic vertical example(s) against a temporary SQLite database.");
}

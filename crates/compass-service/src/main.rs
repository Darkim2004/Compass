use anyhow::Result;
use compass_service::{Launch, NotInstalled, EXIT_NOT_INSTALLED};

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match compass_service::parse_launch_args(&args)? {
        Launch::Service => compass_service::run_service(),
        Launch::Foreground => compass_service::run_foreground(),
        Launch::Manage(command) => match compass_service::manage_service(command) {
            Ok(messages) => {
                for message in messages {
                    println!("{message}");
                }
                Ok(())
            }
            // The setup program tells this apart from a failed stop.
            Err(error) if error.is::<NotInstalled>() => {
                eprintln!("Error: {error:#}");
                std::process::exit(EXIT_NOT_INSTALLED);
            }
            Err(error) => Err(error),
        },
    }
}

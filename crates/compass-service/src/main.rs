use anyhow::Result;
use compass_service::{
    Launch, NotInstalled, Reported, ServiceCommand, EXIT_NOT_INSTALLED, EXIT_PREPARE_FAILED,
};

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match compass_service::parse_launch_args(&args)? {
        Launch::Service => compass_service::run_service(),
        Launch::Foreground => match compass_service::run_foreground() {
            Err(error) if error.is::<Reported>() => std::process::exit(1),
            other => other,
        },
        Launch::Manage(command) => match compass_service::manage_service(command) {
            Ok(messages) => {
                for message in messages {
                    println!("{message}");
                }
                Ok(())
            }
            Err(error) if error.is::<NotInstalled>() => {
                eprintln!("Error: {error:#}");
                std::process::exit(EXIT_NOT_INSTALLED);
            }
            Err(error) if command == ServiceCommand::InstallerPrepare => {
                eprintln!("Error: {error:#}");
                std::process::exit(EXIT_PREPARE_FAILED);
            }
            Err(error) => Err(error),
        },
    }
}

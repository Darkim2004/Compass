use anyhow::Result;
use compass_service::{
    Launch, NotInstalled, ServiceCommand, EXIT_NOT_INSTALLED, EXIT_PREPARE_FAILED,
};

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
            // The setup program tells these apart from each other and from
            // an unknown argument (exit code 1).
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

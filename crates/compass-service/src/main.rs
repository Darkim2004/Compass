use anyhow::Result;
use compass_service::Launch;

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match compass_service::parse_launch_args(&args)? {
        Launch::Service => compass_service::run_service(),
        Launch::Foreground => compass_service::run_foreground(),
        Launch::Manage(command) => {
            for message in compass_service::manage_service(command)? {
                println!("{message}");
            }
            Ok(())
        }
    }
}

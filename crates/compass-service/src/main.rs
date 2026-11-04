use anyhow::{anyhow, Result};

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [flag] if flag == "--foreground" => compass_service::run_foreground(),
        [action]
            if ["--install", "--start", "--stop", "--uninstall"].contains(&action.as_str()) =>
        {
            compass_service::manage_service(&action[2..])
        }
        [] => compass_service::run_service(),
        _ => Err(anyhow!(
            "usage: compass-service [--foreground|--install|--start|--stop|--uninstall]"
        )),
    }
}

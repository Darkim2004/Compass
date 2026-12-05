use super::*;

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|arg| arg.to_string()).collect()
}

#[test]
fn installer_launch_arguments_select_service_mode() {
    let args: Vec<String> = service_launch_arguments()
        .into_iter()
        .map(|arg| arg.into_string().unwrap())
        .collect();
    assert_eq!(parse_launch_args(&args).unwrap(), Launch::Service);
}

#[test]
fn launch_arguments_cover_every_mode() {
    let parse = |args: &[&str]| parse_launch_args(&strings(args));
    assert_eq!(parse(&[]).unwrap(), Launch::Service);
    assert_eq!(parse(&["--foreground"]).unwrap(), Launch::Foreground);
    assert_eq!(
        parse(&["--uninstall"]).unwrap(),
        Launch::Manage(ServiceCommand::Uninstall { purge: false })
    );
    assert_eq!(
        parse(&["--install", "--no-start"]).unwrap(),
        Launch::Manage(ServiceCommand::Install { start: false })
    );
    assert_eq!(
        parse(&["--uninstall", "--purge"]).unwrap(),
        Launch::Manage(ServiceCommand::Uninstall { purge: true })
    );
    assert_eq!(
        parse(&["--installer-prepare"]).unwrap(),
        Launch::Manage(ServiceCommand::InstallerPrepare)
    );
    assert!(parse(&["--installer-prepare", "--purge"]).is_err());
    assert_eq!(
        parse(&["--installer-setup"]).unwrap(),
        Launch::Manage(ServiceCommand::InstallerSetup)
    );
    assert_eq!(
        parse(&["--installer-remove"]).unwrap(),
        Launch::Manage(ServiceCommand::InstallerRemove { purge: false })
    );
    assert_eq!(
        parse(&["--installer-remove", "--purge"]).unwrap(),
        Launch::Manage(ServiceCommand::InstallerRemove { purge: true })
    );
    assert!(parse(&["--installer-setup", "--no-start"]).is_err());
    assert!(parse(&["--installer-remove", "--no-start"]).is_err());
    assert!(parse(&["--bogus"]).is_err());
    assert!(parse(&["install"]).is_err());
    assert!(parse(&["--service", "--foreground"]).is_err());
    assert!(parse(&["--foreground", "--purge"]).is_err());
}

#[test]
fn service_commands_accept_only_their_own_options() {
    let parse = |args: &[&str]| parse_service_command(&strings(args));
    assert_eq!(
        parse(&["install"]).unwrap(),
        ServiceCommand::Install { start: true }
    );
    assert_eq!(
        parse(&["INSTALL", "--no-start"]).unwrap(),
        ServiceCommand::Install { start: false }
    );
    assert_eq!(parse(&["start"]).unwrap(), ServiceCommand::Start);
    assert_eq!(parse(&["stop"]).unwrap(), ServiceCommand::Stop);
    assert_eq!(
        parse(&["uninstall", "--purge"]).unwrap(),
        ServiceCommand::Uninstall { purge: true }
    );
    assert!(parse(&[]).is_err());
    assert!(parse(&["restart"]).is_err());
    assert!(parse(&["install", "--purge"]).is_err());
    assert!(parse(&["uninstall", "--no-start"]).is_err());
    assert!(parse(&["start", "--no-start"]).is_err());
    // The setup program's operations are not `compass service` commands.
    assert!(parse(&["installer-setup"]).is_err());
    assert!(parse(&["installer-remove", "--purge"]).is_err());
}

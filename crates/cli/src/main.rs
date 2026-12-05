use beankey_cli::args::{USAGE, parse_arguments};
use beankey_cli::{
    CliError, Command, InstallOutcome, SetupTarget, StopOutcome, daemon_lock_path, install,
    models_directory, status, stop_daemon,
};

fn main() {
    let command = match parse_arguments(std::env::args_os().skip(1)) {
        Ok(command) => command,
        Err(message) => {
            eprintln!("{message}");
            std::process::exit(2);
        }
    };
    if let Err(error) = run(command) {
        eprintln!("beankey: {error}");
        std::process::exit(1);
    }
}

fn run(command: Command) -> Result<(), CliError> {
    match command {
        Command::Help => {
            println!("{USAGE}");
            Ok(())
        }
        Command::Setup(target) => setup(target),
        Command::Status => print_status(),
    }
}

fn setup(target: SetupTarget) -> Result<(), CliError> {
    let models_directory = models_directory()?;
    let mut changed = false;
    for target in target.targets() {
        let spec = target.install_spec();
        match install(&spec, &models_directory)? {
            InstallOutcome::AlreadyInstalled => println!("{}: already installed", spec.name()),
            InstallOutcome::Installed => {
                println!("{}: installed", spec.name());
                changed = true;
            }
        }
    }
    if changed {
        reload_daemon()?;
    }
    Ok(())
}

fn print_status() -> Result<(), CliError> {
    let models_directory = models_directory()?;
    println!("models directory: {}", models_directory.display());
    for target in beankey_cli::Target::ALL {
        let state = status(&target.install_spec(), &models_directory)?;
        println!("{}: {state}", target.name());
    }
    Ok(())
}

fn reload_daemon() -> Result<(), CliError> {
    let Some(lock_path) = daemon_lock_path() else {
        return Ok(());
    };
    match stop_daemon(&lock_path)? {
        StopOutcome::Stopped(pid) => println!("beankey-daemon: stopped (pid {pid})"),
        StopOutcome::NotRunning => {}
        StopOutcome::UnknownProcess => {
            eprintln!("beankey: warning: the running beankey-daemon did not record a usable PID");
        }
    }
    Ok(())
}

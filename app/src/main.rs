#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    let options = match lune::parse_cli() {
        Ok(lune::CliAction::Run(options)) => options,
        Ok(lune::CliAction::Msg(action)) => {
            return match action {
                lune::MsgAction::List => {
                    for socket in lune::list_ipc_sockets() {
                        println!("{}", socket.display());
                    }
                    std::process::ExitCode::SUCCESS
                }
                lune::MsgAction::Send { socket, command } => {
                    match lune::send_ipc_command(socket.as_deref(), &command) {
                        Ok(()) => std::process::ExitCode::SUCCESS,
                        Err(error) => {
                            eprintln!("lune msg: {error}");
                            std::process::ExitCode::FAILURE
                        }
                    }
                }
            };
        }
        Ok(lune::CliAction::Help) => {
            print!("{}", lune::HELP_TEXT);
            return std::process::ExitCode::SUCCESS;
        }
        Ok(lune::CliAction::Version) => {
            println!("{}", lune::VERSION_TEXT);
            return std::process::ExitCode::SUCCESS;
        }
        Err(error) => {
            eprintln!("lune: {error}\nTry 'lune --help' for more information.");
            return std::process::ExitCode::from(2);
        }
    };

    lune::init_logging();

    log::debug!("Creating the Wayland event loop");
    match lune::run_desktop(options) {
        Ok(()) => {
            log::logger().flush();
            std::process::ExitCode::SUCCESS
        }
        Err(error) => {
            log::error!("{error}");
            log::logger().flush();
            if let Some(path) = lune::active_log_path() {
                eprintln!("lune: log written to {}", path.display());
            }
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {
    compile_error!("Lune desktop requires Linux with Wayland.");
}

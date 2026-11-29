//! Runs `dibsd` as a Windows service.
//!
//! ```text
//! dibsd-service install [--name NAME] [--log FILE] [--] <dibsd flags>
//! dibsd-service uninstall [--name NAME]
//! ```
//!
//! `install` registers the service (starts at boot, restarts after a failure); start and stop it with `Start-Service`
//! and `Stop-Service` (or `sc`). The service runs the `dibsd.exe` next to this file with the given flags as a child
//! process and writes what it prints to the log file (default `%ProgramData%\dibs\dibsd.log`). `dibsd` itself forbids
//! unsafe code, and a service needs an FFI entry point, so it is a separate program. A stop is a hard kill of the
//! child, like a crash: a single node loses up to one snapshot interval (`--snapshot-ms`), a cluster node catches up
//! from the others.

#[cfg(not(windows))]
fn main() {
    eprintln!("dibsd-service is for Windows only; on Linux use the systemd unit (deploy/systemd).");
    std::process::exit(2);
}

#[cfg(windows)]
fn main() {
    if let Err(e) = win::main() {
        eprintln!("dibsd-service: {e}");
        std::process::exit(1);
    }
}

#[cfg(windows)]
mod win {
    use std::ffi::OsString;
    use std::fs::OpenOptions;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::sync::mpsc;
    use std::time::Duration;
    use windows_service::service::{
        ServiceAccess, ServiceAction, ServiceActionType, ServiceControl, ServiceControlAccept,
        ServiceErrorControl, ServiceExitCode, ServiceFailureActions, ServiceFailureResetPeriod,
        ServiceInfo, ServiceStartType, ServiceState, ServiceStatus, ServiceType,
    };
    use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
    use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};
    use windows_service::{define_windows_service, service_dispatcher};

    const DEFAULT_NAME: &str = "dibsd";
    const TYPE: ServiceType = ServiceType::OWN_PROCESS;

    /// Flags whose value is a file path: made absolute at install, because a service starts in `System32`.
    const PATH_FLAGS: &[&str] = &[
        "--data",
        "--tls-cert",
        "--tls-key",
        "--tls-client-ca",
        "--auth-file",
        "--peer-secret-file",
        "--peer-tls-cert",
        "--peer-tls-key",
        "--peer-tls-ca",
        "--policy",
        "--audit-log",
    ];

    /// The service's own flags, then `--`, then the flags for `dibsd`.
    struct Parsed {
        name: String,
        log: Option<PathBuf>,
        dibsd: Vec<String>,
    }

    fn parse(args: &[String]) -> Result<Parsed, String> {
        let mut p = Parsed {
            name: DEFAULT_NAME.into(),
            log: None,
            dibsd: Vec::new(),
        };
        let mut it = args.iter();
        while let Some(a) = it.next() {
            match a.as_str() {
                "--name" => p.name = it.next().ok_or("--name needs a value")?.clone(),
                "--log" => p.log = Some(it.next().ok_or("--log needs a value")?.into()),
                "--" => {
                    p.dibsd = it.by_ref().cloned().collect();
                }
                other => {
                    // No `--`: everything from the first unknown word on is for dibsd.
                    p.dibsd.push(other.to_string());
                    p.dibsd.extend(it.by_ref().cloned());
                }
            }
        }
        Ok(p)
    }

    fn absolute(p: &str) -> Result<String, String> {
        std::path::absolute(p)
            .map(|a| a.to_string_lossy().into_owned())
            .map_err(|e| format!("{p}: {e}"))
    }

    fn default_log() -> PathBuf {
        let base = std::env::var_os("ProgramData").unwrap_or_else(|| "C:\\ProgramData".into());
        PathBuf::from(base).join("dibs").join("dibsd.log")
    }

    pub fn main() -> Result<(), String> {
        let args: Vec<String> = std::env::args().skip(1).collect();
        match args.first().map(String::as_str) {
            Some("install") => install(&parse(&args[1..])?),
            Some("uninstall") => uninstall(&parse(&args[1..])?.name),
            Some("run") => {
                service_dispatcher::start(DEFAULT_NAME, ffi_service_main)
                    .map_err(|e| format!("not started by the service manager? {e}"))
            }
            _ => Err("usage: dibsd-service install [--name NAME] [--log FILE] [--] <dibsd flags> | uninstall [--name NAME]".into()),
        }
    }

    fn install(p: &Parsed) -> Result<(), String> {
        let log = match &p.log {
            Some(l) => absolute(&l.to_string_lossy())?,
            None => default_log().to_string_lossy().into_owned(),
        };
        // Make the file paths absolute before they go into the service's command line.
        let mut dibsd = Vec::new();
        let mut it = p.dibsd.iter();
        while let Some(a) = it.next() {
            dibsd.push(a.clone());
            if PATH_FLAGS.contains(&a.as_str()) {
                if let Some(v) = it.next() {
                    dibsd.push(if v == "-" { v.clone() } else { absolute(v)? });
                }
            }
        }
        let me = std::env::current_exe().map_err(|e| e.to_string())?;
        if !me.with_file_name("dibsd.exe").exists() {
            return Err(format!(
                "dibsd.exe must be next to {}",
                me.to_string_lossy()
            ));
        }
        let mut launch: Vec<OsString> = vec![
            "run".into(),
            "--name".into(),
            p.name.clone().into(),
            "--log".into(),
            log.into(),
            "--".into(),
        ];
        launch.extend(dibsd.into_iter().map(OsString::from));
        let info = ServiceInfo {
            name: p.name.clone().into(),
            display_name: "Dibs".into(),
            service_type: TYPE,
            start_type: ServiceStartType::AutoStart,
            error_control: ServiceErrorControl::Normal,
            executable_path: me,
            launch_arguments: launch,
            dependencies: vec![],
            account_name: None, // LocalSystem; change with `sc config <name> obj= ...`
            account_password: None,
        };
        let m = ServiceManager::local_computer(
            None::<&str>,
            ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE,
        )
        .map_err(|e| format!("service manager (run as Administrator): {e}"))?;
        let s = m
            // Restart actions need START as well as CHANGE_CONFIG.
            .create_service(&info, ServiceAccess::CHANGE_CONFIG | ServiceAccess::START)
            .map_err(|e| format!("create service: {e}"))?;
        let _ = s.set_description(
            "Dibs: who owns a record right now, who is waiting, and in what order.",
        );
        // A crash or a non-zero exit restarts it: after 5 s, 5 s, then 30 s; the count resets after a day.
        let restart = |secs| ServiceAction {
            action_type: ServiceActionType::Restart,
            delay: Duration::from_secs(secs),
        };
        s.update_failure_actions(ServiceFailureActions {
            reset_period: ServiceFailureResetPeriod::After(Duration::from_secs(86_400)),
            reboot_msg: None,
            command: None,
            actions: Some(vec![restart(5), restart(5), restart(30)]),
        })
        .map_err(|e| format!("failure actions: {e}"))?;
        s.set_failure_actions_on_non_crash_failures(true)
            .map_err(|e| format!("failure actions: {e}"))?;
        println!(
            "installed service {} (start it with: Start-Service {})",
            p.name, p.name
        );
        Ok(())
    }

    fn uninstall(name: &str) -> Result<(), String> {
        let m = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
            .map_err(|e| format!("service manager (run as Administrator): {e}"))?;
        let s = m
            .open_service(
                name,
                ServiceAccess::QUERY_STATUS | ServiceAccess::STOP | ServiceAccess::DELETE,
            )
            .map_err(|e| format!("open service {name}: {e}"))?;
        if s.query_status().map_err(|e| e.to_string())?.current_state != ServiceState::Stopped {
            let _ = s.stop();
            for _ in 0..50 {
                if s.query_status().map_err(|e| e.to_string())?.current_state
                    == ServiceState::Stopped
                {
                    break;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        }
        s.delete().map_err(|e| format!("delete service: {e}"))?;
        println!("removed service {name}");
        Ok(())
    }

    define_windows_service!(ffi_service_main, service_main);

    fn service_main(arguments: Vec<OsString>) {
        // The launch arguments are in the process command line; the arguments here are only those of `Start-Service -ArgumentList`.
        let _ = arguments;
        let args: Vec<String> = std::env::args().skip(2).collect();
        let parsed = match parse(&args) {
            Ok(p) => p,
            Err(e) => {
                log_line(&default_log(), &format!("dibsd-service: {e}"));
                return;
            }
        };
        let log = parsed.log.clone().unwrap_or_else(default_log);
        if let Err(e) = run_service(&parsed, &log) {
            log_line(&log, &format!("dibsd-service: {e}"));
        }
    }

    fn log_line(path: &Path, line: &str) {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
            use std::io::Write;
            let _ = writeln!(f, "{line}");
        }
    }

    fn status(state: ServiceState, code: u32, hint: Duration) -> ServiceStatus {
        ServiceStatus {
            service_type: TYPE,
            current_state: state,
            controls_accepted: if state == ServiceState::Running {
                ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN
            } else {
                ServiceControlAccept::empty()
            },
            exit_code: ServiceExitCode::Win32(code),
            checkpoint: 0,
            wait_hint: hint,
            process_id: None,
        }
    }

    fn run_service(p: &Parsed, log: &Path) -> Result<(), String> {
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let handle = service_control_handler::register(p.name.as_str(), move |c| match c {
            ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
            ServiceControl::Stop | ServiceControl::Shutdown => {
                let _ = stop_tx.send(());
                ServiceControlHandlerResult::NoError
            }
            _ => ServiceControlHandlerResult::NotImplemented,
        })
        .map_err(|e| e.to_string())?;
        let set = |s: ServiceStatus| handle.set_service_status(s).map_err(|e| e.to_string());
        set(status(
            ServiceState::StartPending,
            0,
            Duration::from_secs(10),
        ))?;

        if let Some(dir) = log.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let out = OpenOptions::new()
            .create(true)
            .append(true)
            .open(log)
            .map_err(|e| format!("{}: {e}", log.display()))?;
        let exe = std::env::current_exe()
            .map_err(|e| e.to_string())?
            .with_file_name("dibsd.exe");
        let spawn = || {
            log_line(
                log,
                &format!(
                    "dibsd-service: starting {} {}",
                    exe.display(),
                    p.dibsd.join(" ")
                ),
            );
            let o = out.try_clone().map_err(|e| e.to_string())?;
            let e = out.try_clone().map_err(|e| e.to_string())?;
            Command::new(&exe)
                .args(&p.dibsd)
                .stdin(Stdio::null())
                .stdout(o)
                .stderr(e)
                .spawn()
                .map_err(|e| format!("cannot start {}: {e}", exe.display()))
        };
        let mut child = match spawn() {
            Ok(c) => c,
            Err(e) => {
                log_line(log, &format!("dibsd-service: {e}"));
                set(status(ServiceState::Stopped, 2, Duration::ZERO))?;
                return Ok(());
            }
        };
        set(status(ServiceState::Running, 0, Duration::ZERO))?;

        // The wrapper keeps `dibsd` running itself (5 s, then up to 30 s between tries if it keeps dying), so it does
        // not depend on the service manager's failure actions, which only fire when the wrapper itself exits.
        let mut started = std::time::Instant::now();
        let mut backoff = Duration::from_secs(5);
        let mut retry_at: Option<std::time::Instant> = None;
        loop {
            match stop_rx.recv_timeout(Duration::from_millis(500)) {
                Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                    set(status(
                        ServiceState::StopPending,
                        0,
                        Duration::from_secs(10),
                    ))?;
                    let _ = child.kill();
                    let _ = child.wait();
                    log_line(log, "dibsd-service: stopped");
                    return set(status(ServiceState::Stopped, 0, Duration::ZERO));
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            match retry_at {
                None => {
                    if let Ok(Some(s)) = child.try_wait() {
                        log_line(log, &format!("dibsd-service: dibsd exited with {s}"));
                        if started.elapsed() > Duration::from_secs(60) {
                            backoff = Duration::from_secs(5);
                        }
                        retry_at = Some(std::time::Instant::now() + backoff);
                        backoff = (backoff * 2).min(Duration::from_secs(30));
                    }
                }
                Some(at) if std::time::Instant::now() >= at => match spawn() {
                    Ok(c) => {
                        child = c;
                        started = std::time::Instant::now();
                        retry_at = None;
                    }
                    Err(e) => {
                        log_line(log, &format!("dibsd-service: {e}"));
                        retry_at = Some(std::time::Instant::now() + backoff);
                    }
                },
                Some(_) => {}
            }
        }
    }
}

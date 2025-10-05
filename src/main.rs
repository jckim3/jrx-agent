use anyhow::{Context, Result};
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use std::{fs, io::Write, path::PathBuf, time::Duration};
use tokio::{net::TcpStream, time::sleep};
use tracing::{error, info};
use windows_service::{
    define_windows_service,
    service::{
        ServiceAccess, ServiceControl, ServiceControlAccept, ServiceErrorControl, ServiceExitCode,
        ServiceInfo, ServiceStartType, ServiceState, ServiceStatus, ServiceType,
    },
    service_control_handler::{self, ServiceControlHandlerResult},
    service_manager::{ServiceManager, ServiceManagerAccess},
};

const SERVICE_NAME: &str = "JRXAgent";
const SERVICE_DISPLAY_NAME: &str = "JRX Remote Agent";
const SERVICE_DESCRIPTION: &str = "Headless JRX remote support agent (service only).";

#[derive(Debug, Serialize, Deserialize, Clone)]
struct Config {
    server_host: String,
    rendezvous_port: u16,
    relay_port: u16,
    device_id: String,
    fixed_password: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            server_host: "rdesk.carriagemotorinn.com".into(),
            rendezvous_port: 21116,
            relay_port: 21117,
            device_id: "unknown-device".into(),
            fixed_password: "JRXRemote123!".into(),
        }
    }
}

fn config_dir() -> Result<PathBuf> {
    let proj = ProjectDirs::from("com", "JRX", "JRXAgent")
        .context("Failed to resolve ProjectDirs")?;
    Ok(proj.config_dir().to_path_buf())
}

fn config_path() -> Result<PathBuf> {
    Ok(config_dir()?.join("config.toml"))
}

fn ensure_config() -> Result<Config> {
    let path = config_path()?;
    if !path.exists() {
        let cfg = Config::default();
        fs::create_dir_all(path.parent().unwrap())?;
        let s = toml::to_string_pretty(&cfg)?;
        let mut f = fs::File::create(&path)?;
        f.write_all(s.as_bytes())?;
        Ok(cfg)
    } else {
        let s = fs::read_to_string(&path)?;
        let cfg: Config = toml::from_str(&s)?;
        Ok(cfg)
    }
}

async fn heartbeat_loop(cfg: Config) -> Result<()> {
    loop {
        let addr = format!("{}:{}", cfg.server_host, cfg.rendezvous_port);
        match TcpStream::connect(&addr).await {
            Ok(_) => info!("Heartbeat OK -> {}", addr),
            Err(e) => error!("Heartbeat FAIL -> {} ({})", addr, e),
        }
        sleep(Duration::from_secs(15)).await;
    }
}

async fn run_agent() -> Result<()> {
    tracing_subscriber::fmt().with_target(false).init();
    let cfg = ensure_config().context("Failed to prepare config")?;
    info!("JRXAgent starting with {:?}", cfg);
    heartbeat_loop(cfg).await?;
    Ok(())
}

fn install_service(binary_path: &str) -> Result<()> {
    // ServiceInfo는 windows-service 0.6에서 OsString 기반 필드를 사용합니다.
    let service_info = ServiceInfo {
        name: SERVICE_NAME.into(),                 // <- OsString
        display_name: SERVICE_DISPLAY_NAME.into(), // <- OsString
        service_type: ServiceType::OWN_PROCESS,
        start_type: ServiceStartType::AutoStart,   // 자동 시작
        error_control: ServiceErrorControl::Normal,
        executable_path: PathBuf::from(binary_path),
        launch_arguments: vec!["--service".into()],
        dependencies: vec![],    // 의존 서비스 없으면 빈 벡터
        account_name: None,      // LocalSystem
        account_password: None,
    };

    let manager = ServiceManager::local_computer(
        None::<&str>,
        ServiceManagerAccess::CREATE_SERVICE | ServiceManagerAccess::CONNECT,
    )?;

    let service = manager.create_service(
        &service_info,
        ServiceAccess::CHANGE_CONFIG
            | ServiceAccess::QUERY_STATUS
            | ServiceAccess::START
            | ServiceAccess::STOP,
    )?;

    service.set_description(SERVICE_DESCRIPTION)?;
    Ok(())
}

fn uninstall_service() -> Result<()> {
    let manager =
        ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)?;
    // open_service는 이름 문자열로 열 수 있습니다.
    let service = manager.open_service(SERVICE_NAME, ServiceAccess::all())?;
    service.delete()?;
    Ok(())
}

define_windows_service!(ffi_service_main, service_main);

fn service_main(_args: Vec<std::ffi::OsString>) {
    if let Err(e) = run_service() {
        let _ = fs::write("C:\\Windows\\Temp\\jrx_agent_service_err.txt", format!("{:?}", e));
    }
}

fn run_service() -> Result<()> {
    let (shutdown_tx, shutdown_rx) = std::sync::mpsc::channel::<()>();

    let status_handle = service_control_handler::register(SERVICE_NAME, move |control_event| {
        match control_event {
            ServiceControl::Stop | ServiceControl::Interrogate => {
                let _ = shutdown_tx.send(());
                ServiceControlHandlerResult::NoError
            }
            _ => ServiceControlHandlerResult::NotImplemented,
        }
    })?;

    status_handle.set_service_status(ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: ServiceState::Running,
        controls_accepted: ServiceControlAccept::STOP,
        exit_code: ServiceExitCode::Win32(0),
        checkpoint: 0,
        wait_hint: Duration::from_secs(10),
        process_id: None,
    })?;

    let rt = tokio::runtime::Runtime::new()?;
    rt.spawn(async move {
        let _ = run_agent().await;
    });

    let _ = shutdown_rx.recv();

    status_handle.set_service_status(ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: ServiceState::Stopped,
        controls_accepted: ServiceControlAccept::empty(),
        exit_code: ServiceExitCode::Win32(0),
        checkpoint: 0,
        wait_hint: Duration::from_secs(0),
        process_id: None,
    })?;
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();

    if args.iter().any(|a| a == "--install") {
        let exe = std::env::current_exe()?;
        println!("Installing service: {}", exe.display());
        install_service(&exe.to_string_lossy())?;
        println!("Done. Start with:  sc start {}", SERVICE_NAME);
        return Ok(());
    }
    if args.iter().any(|a| a == "--uninstall") {
        println!("Stopping & uninstalling service (if exists)...");
        let _ = std::process::Command::new("sc").args(["stop", SERVICE_NAME]).status();
        uninstall_service()?;
        println!("Removed.");
        return Ok(());
    }
    if args.iter().any(|a| a == "--console") {
        let rt = tokio::runtime::Runtime::new()?;
        rt.block_on(run_agent())?;
        return Ok(());
    }
    if args.iter().any(|a| a == "--service") {
        windows_service::service_dispatcher::start(SERVICE_NAME, ffi_service_main)?;
        return Ok(());
    }

    // 기본: 콘솔 모드 실행
    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(run_agent())
}

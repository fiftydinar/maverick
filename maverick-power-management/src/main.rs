//! Session power policy: idle lock, display power, battery/lid suspend.
//!
//! This process runs inside the X session. It owns policy, not authentication:
//! it starts `maverick-lockscreen` when the session goes idle and before a
//! suspend, while PAM and the lock UI stay in that separate process.

mod config;

use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use config::PowerConfig;
use x11rb::connection::Connection;
use x11rb::protocol::dpms::{ConnectionExt as DpmsExt, DPMSMode};
use x11rb::protocol::screensaver::ConnectionExt as ScreenSaverExt;
use x11rb::protocol::xproto::Window;
use x11rb::rust_connection::RustConnection;

#[derive(Debug, Clone)]
struct Battery {
    percent: Option<u8>,
    charging: bool,
    present: bool,
}

#[derive(Debug, Clone)]
struct PowerState {
    battery: Battery,
    ac_online: bool,
    lid_closed: Option<bool>,
}

#[derive(Clone)]
struct LockController {
    child: Arc<Mutex<Option<Child>>>,
    command: String,
}

impl LockController {
    fn new(command: String) -> Self {
        Self {
            child: Arc::new(Mutex::new(None)),
            command,
        }
    }

    /// Start the lock screen unless it is already running.
    fn start(&self) -> bool {
        let Ok(mut slot) = self.child.lock() else {
            return false;
        };

        if let Some(child) = slot.as_mut() {
            match child.try_wait() {
                Ok(None) => return true,
                Ok(Some(_)) | Err(_) => *slot = None,
            }
        }

        match Command::new("sh")
            .arg("-c")
            .arg(&self.command)
            .stdin(Stdio::null())
            .spawn()
        {
            Ok(child) => {
                *slot = Some(child);
                true
            }
            Err(err) => {
                tracing::warn!(%err, command = %self.command, "cannot start the lock screen");
                false
            }
        }
    }

    fn running(&self) -> bool {
        let Ok(mut slot) = self.child.lock() else {
            return false;
        };
        let Some(child) = slot.as_mut() else {
            return false;
        };
        match child.try_wait() {
            Ok(None) => true,
            Ok(Some(_)) | Err(_) => {
                *slot = None;
                false
            }
        }
    }
}

struct Display {
    conn: RustConnection,
    root: Window,
    off: bool,
    dpms_available: bool,
}

impl Display {
    fn new() -> Result<Self> {
        let (conn, screen_num) =
            RustConnection::connect(None).context("cannot open the X display")?;
        let root = conn.setup().roots[screen_num].root;
        let dpms_available = conn
            .dpms_get_version(1, 1)
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .is_some();
        Ok(Self {
            conn,
            root,
            off: false,
            dpms_available,
        })
    }

    fn idle_ms(&self) -> Result<u32> {
        Ok(self
            .conn
            .screensaver_query_info(self.root)?
            .reply()?
            .ms_since_user_input)
    }

    fn set_off(&mut self, off: bool) {
        if self.off == off || !self.dpms_available {
            return;
        }
        let mode = if off { DPMSMode::OFF } else { DPMSMode::ON };
        if let Err(err) = self.conn.dpms_force_level(mode) {
            tracing::debug!(%err, off, "cannot change DPMS state");
            return;
        }
        let _ = self.conn.flush();
        self.off = off;
        tracing::info!(off, "display DPMS state changed");
    }
}

fn read_trim(path: impl AsRef<Path>) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|value| value.trim().to_string())
}

fn read_power() -> PowerState {
    let mut percent_sum = 0u32;
    let mut percent_count = 0u32;
    let mut charging = false;
    let mut present = false;
    let mut ac_online = false;

    if let Ok(entries) = std::fs::read_dir("/sys/class/power_supply") {
        for entry in entries.flatten() {
            let path = entry.path();
            match read_trim(path.join("type")).as_deref() {
                Some("Battery") => {
                    present = true;
                    if let Some(capacity) =
                        read_trim(path.join("capacity")).and_then(|value| value.parse::<u32>().ok())
                    {
                        percent_sum += capacity.min(100);
                        percent_count += 1;
                    }
                    if matches!(
                        read_trim(path.join("status")).as_deref(),
                        Some("Charging" | "Full")
                    ) {
                        charging = true;
                    }
                }
                Some("Mains" | "USB" | "USB_C")
                    if read_trim(path.join("online")).as_deref() == Some("1") =>
                {
                    ac_online = true;
                }
                _ => {}
            }
        }
    }

    PowerState {
        battery: Battery {
            percent: (percent_count > 0).then(|| (percent_sum / percent_count) as u8),
            charging,
            present,
        },
        ac_online,
        lid_closed: lid_closed(),
    }
}

fn lid_closed() -> Option<bool> {
    let entries = std::fs::read_dir("/proc/acpi/button/lid").ok()?;
    for entry in entries.flatten() {
        let state = read_trim(entry.path().join("state"))?;
        if state.ends_with("closed") {
            return Some(true);
        }
        if state.ends_with("open") {
            return Some(false);
        }
    }
    None
}

fn backlight_path() -> Option<PathBuf> {
    std::fs::read_dir("/sys/class/backlight")
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .next()
}

fn brightness() -> Option<(u32, u32)> {
    let path = backlight_path()?;
    let current = read_trim(path.join("brightness"))?.parse().ok()?;
    let max = read_trim(path.join("max_brightness"))?.parse().ok()?;
    (max > 0).then_some((current, max))
}

fn adjust_brightness(direction: i8) -> Result<()> {
    let path = backlight_path().context("no backlight device")?;
    let (current, max) = brightness().context("cannot read brightness")?;
    let step = (max / 20).max(1) as i32;
    let next = (current as i32 + step * i32::from(direction)).clamp(1, max as i32) as u32;
    std::fs::write(path.join("brightness"), next.to_string())
        .with_context(|| format!("cannot write {}/brightness", path.display()))?;
    println!("brightness: {}%", (next * 100 / max).min(100));
    Ok(())
}

fn print_status() {
    let state = read_power();
    let battery = match state.battery.percent {
        Some(percent) if state.battery.charging => format!("{percent}% charging"),
        Some(percent) => format!("{percent}% discharging"),
        None if state.battery.present => "battery present, no capacity".into(),
        None => "no battery".into(),
    };
    let brightness = brightness()
        .map(|(current, max)| format!("{}%", (current * 100 / max).min(100)))
        .unwrap_or_else(|| "unavailable".into());
    let lid = match state.lid_closed {
        Some(true) => "closed",
        Some(false) => "open",
        None => "unknown",
    };
    println!("battery: {battery}");
    println!("ac: {}", if state.ac_online { "online" } else { "offline" });
    println!("lid: {lid}");
    println!("brightness: {brightness}");
}

fn suspend(lock: &LockController, command: &str) -> bool {
    if !lock.start() {
        tracing::warn!("not suspending because the lock screen did not start");
        return false;
    }
    // The lock screen has to be on screen before logind freezes the session.
    std::thread::sleep(Duration::from_millis(800));
    if !lock.running() {
        tracing::warn!("not suspending because the lock screen exited");
        return false;
    }

    match Command::new("sh").arg("-c").arg(command).status() {
        Ok(status) if status.success() => {
            tracing::info!(command, "suspend requested");
            true
        }
        Ok(status) => {
            tracing::warn!(%status, command, "suspend command failed");
            false
        }
        Err(err) => {
            tracing::warn!(%err, command, "cannot run the suspend command");
            false
        }
    }
}

fn spawn_sleep_monitor(lock: LockController) {
    let thread = std::thread::Builder::new()
        .name("maverick-sleep-monitor".into())
        .spawn(move || {
            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime,
                Err(err) => {
                    tracing::warn!(%err, "cannot start the login1 monitor");
                    return;
                }
            };
            runtime.block_on(async move {
                if let Err(err) = listen_for_sleep(lock).await {
                    tracing::warn!(%err, "login1 sleep monitor stopped");
                }
            });
        });
    if let Err(err) = thread {
        tracing::warn!(%err, "cannot spawn the login1 sleep monitor");
    }
}

async fn listen_for_sleep(lock: LockController) -> Result<()> {
    use futures_util::StreamExt;

    let connection = zbus::Connection::system()
        .await
        .context("cannot connect to the system bus")?;
    let proxy = zbus::Proxy::new(
        &connection,
        "org.freedesktop.login1",
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
    )
    .await
    .context("cannot reach login1")?;
    let mut stream = proxy
        .receive_signal("PrepareForSleep")
        .await
        .context("cannot subscribe to PrepareForSleep")?;

    while let Some(message) = stream.next().await {
        let sleeping = message.body().deserialize::<bool>().unwrap_or(false);
        if !sleeping {
            continue;
        }

        // The signal means logind is about to freeze the system. Start the
        // lock screen and give it enough time to map its window and grab input.
        if lock.start() {
            tokio::time::sleep(Duration::from_millis(800)).await;
        }
    }
    Ok(())
}

fn run_daemon(config: PowerConfig, lock: LockController) -> Result<()> {
    let mut display = Display::new()?;
    spawn_sleep_monitor(lock.clone());

    let mut lid_latched = false;
    let mut battery_latched = false;
    let interval = config.poll_interval();

    loop {
        if let Ok(idle) = display.idle_ms() {
            let idle = u64::from(idle) / 1000;
            if config.idle_lock_secs > 0 && idle >= config.idle_lock_secs {
                lock.start();
            }
            if config.idle_dpms_secs > 0 {
                display.set_off(idle >= config.idle_dpms_secs);
            } else {
                display.set_off(false);
            }
        }

        let state = read_power();
        if state.lid_closed == Some(false) || state.ac_online {
            lid_latched = false;
        }
        if state.ac_online
            || state
                .battery
                .percent
                .is_some_and(|percent| percent > config.low_battery_percent.saturating_add(5))
        {
            battery_latched = false;
        }

        if config.suspend_on_lid && state.lid_closed == Some(true) && !lid_latched {
            lid_latched = true;
            suspend(&lock, &config.suspend_command);
        }

        if config.suspend_on_low_battery
            && !battery_latched
            && !state.battery.charging
            && !state.ac_online
            && state
                .battery
                .percent
                .is_some_and(|percent| percent <= config.low_battery_percent)
        {
            battery_latched = true;
            if suspend(&lock, &config.suspend_command) {
                tracing::warn!("suspended on low battery");
            }
        }

        std::thread::sleep(interval);
    }
}

struct Args {
    config: Option<PathBuf>,
    command: CommandKind,
}

enum CommandKind {
    Run,
    Status,
    Brightness(i8),
    Lock,
    Suspend,
}

fn parse_args() -> Result<Args> {
    let mut config = None;
    let mut command = CommandKind::Run;
    let mut args = std::env::args().skip(1);

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-c" | "--config" => {
                config = Some(PathBuf::from(args.next().context("--config needs a path")?));
            }
            "--status" => command = CommandKind::Status,
            "--lock" => command = CommandKind::Lock,
            "--suspend" => command = CommandKind::Suspend,
            "--brightness" => {
                let direction = args.next().context("--brightness needs up or down")?;
                command = CommandKind::Brightness(match direction.as_str() {
                    "up" | "+" => 1,
                    "down" | "-" => -1,
                    other => bail!("unknown brightness direction {other:?}"),
                });
            }
            "-h" | "--help" => {
                println!(
                    "maverick-power-management [OPTIONS]\n\n\
                     OPTIONS:\n\
                     -c, --config <FILE>   power.toml path\n\
                     --status              print battery, AC, lid and brightness\n\
                     --brightness up|down  change the backlight by 5%\n\
                     --lock                start the lock screen now\n\
                     --suspend             lock, then suspend\n\
                     -h, --help            print this help\n\n\
                     Without a command, runs the idle/battery/suspend daemon."
                );
                std::process::exit(0);
            }
            other => bail!("unknown argument {other:?}"),
        }
    }

    Ok(Args { config, command })
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("maverick-power-management: {err:#}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<()> {
    use tracing_subscriber::EnvFilter;
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn")),
        )
        .try_init();

    let args = parse_args()?;
    let config = PowerConfig::load(args.config.as_deref())?;
    let lock = LockController::new(config.lock_command.clone());

    match args.command {
        CommandKind::Run => run_daemon(config, lock),
        CommandKind::Status => {
            print_status();
            Ok(())
        }
        CommandKind::Brightness(direction) => adjust_brightness(direction),
        CommandKind::Lock => {
            if lock.start() {
                Ok(())
            } else {
                bail!("cannot start {}", config.lock_command)
            }
        }
        CommandKind::Suspend => {
            if suspend(&lock, &config.suspend_command) {
                Ok(())
            } else {
                bail!("suspend was not started")
            }
        }
    }
}

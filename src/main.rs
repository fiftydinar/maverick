//! maverick — an X11 stacking and tiling window manager.
//!
//! Built directly on `x11rb`: the protocol is spoken here, with no toolkit and
//! no Xlib. Everything the WM paints (bar, menus, decorations) is vector art
//! rasterised at the output's own scale factor, so a 1.5x or 2x output gets
//! sharp edges instead of a stretched 1x bitmap.

mod appmenu;
mod bar;
mod client;
mod config;
mod decor;
mod desktop;
mod dock;
mod icons;
mod layout;
mod plugins;
mod popup;
mod scale;
mod spawn;
mod sync;
mod text;
mod theme;
mod tray;
mod wm;
mod x11;

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Result;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

struct Cli {
    config: Option<PathBuf>,
    log: Option<String>,
    list_plugins: bool,
}

fn parse_args() -> std::result::Result<Cli, String> {
    let mut cli = Cli {
        config: None,
        log: None,
        list_plugins: false,
    };

    let mut args = std::env::args().skip(1);

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                print_help();
                std::process::exit(0);
            }
            "-v" | "--version" => {
                println!("maverick {VERSION}");
                std::process::exit(0);
            }
            "--list-plugins" => cli.list_plugins = true,
            "-c" | "--config" => {
                cli.config = Some(PathBuf::from(args.next().ok_or("--config needs a path")?));
            }
            "--log" => {
                cli.log = Some(args.next().ok_or("--log needs a filter")?);
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }

    Ok(cli)
}

fn print_help() {
    println!(
        "maverick {VERSION}
An X11 stacking and tiling window manager, built on x11rb.

USAGE:
    maverick [OPTIONS]

OPTIONS:
    -c, --config <FILE>   Configuration file
                          (default: $XDG_CONFIG_HOME/maverick/config.toml)
        --log <FILTER>    Log filter, for example `warn` or `maverick=debug`
                          (default: $MAVERICK_LOG, else `warn`)
        --list-plugins    List the bar modules and WM plugins that exist
    -v, --version         Print the version
    -h, --help            Print this help

The scale of each output is read from the RandR output property `DPI`, where
96 means 1x. Servers that publish it (phoenix, XLibre, yserver) give per-output
scaling; on stock Xorg every output is 1x and nothing changes."
    );
}

fn init_logging(filter: Option<String>) {
    use tracing_subscriber::{EnvFilter, fmt};

    let filter = filter
        .or_else(|| std::env::var("MAVERICK_LOG").ok())
        .unwrap_or_else(|| "warn".to_string());

    let env = EnvFilter::try_new(&filter).unwrap_or_else(|_| EnvFilter::new("warn"));

    let _ = fmt()
        .with_env_filter(env)
        .with_target(false)
        .with_writer(std::io::stderr)
        .try_init();
}

fn main() -> ExitCode {
    let cli = match parse_args() {
        Ok(cli) => cli,
        Err(error) => {
            eprintln!("maverick: {error}");
            eprintln!("Try `maverick --help`.");
            return ExitCode::from(2);
        }
    };

    init_logging(cli.log);

    if cli.list_plugins {
        print!("{}", plugins::describe());
        return ExitCode::SUCCESS;
    }

    match run(cli.config) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("maverick: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(config_path: Option<PathBuf>) -> Result<()> {
    let config = config::Config::load(config_path.as_deref())?;

    plugins::report_unknown(&config.bar.modules);

    let mut wm = wm::Wm::new(config)?;
    wm.run()
}

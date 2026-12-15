#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::fs::{self, OpenOptions};
use std::time::Duration;
use tracing::error;
use tracing_subscriber::EnvFilter;

use ru_toys::app::{self, RunOptions};
use ru_toys::utils::local_app_dir;

fn init_logging() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let log_dir = local_app_dir().join("logs");

    if fs::create_dir_all(&log_dir).is_ok() {
        let log_path = log_dir.join("rutoys.log");
        if let Ok(file) = OpenOptions::new().create(true).append(true).open(&log_path) {
            let _ = tracing_subscriber::fmt()
                .with_env_filter(filter)
                .with_ansi(false)
                .with_writer(file)
                .try_init();
            return;
        }
    }

    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(false)
        .try_init();
}

fn parse_args() -> RunOptions {
    let mut opts = RunOptions {
        smoke_exit_after: None,
        start_hidden: false,
    };

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--hidden" => opts.start_hidden = true,
            "--smoke-ms" => {
                if let Some(val) = args.next() {
                    if let Ok(ms) = val.parse::<u64>() {
                        opts.smoke_exit_after = Some(Duration::from_millis(ms));
                    }
                }
            }
            _ => {}
        }
    }
    opts
}

fn main() {
    init_logging();
    let options = parse_args();
    if let Err(err) = app::run(options) {
        error!(error = %err, "RuToys fatal startup error");
        std::process::exit(1);
    }
}

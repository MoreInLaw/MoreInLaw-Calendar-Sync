//! Command-line tool. For now only `--dry-run`: read one ICS source (a file or an `https://`
//! link) and print the busy blocks it would import. Nothing is written anywhere. Push mode
//! (FR-6) comes later.

use std::error::Error;
use std::process::ExitCode;

use chrono::Utc;
use moreinlaw_calendar_sync::{
    DetailLevel, EventStatus, IcsSource, SourceConfig, SourceKind, SourceUrl,
};

const USAGE: &str = "\
usage: moreinlaw-calendar-sync --dry-run <file.ics | https://...> [--tz <zone>] [--full]

  --dry-run   read the source and print what would be imported; nothing is written
  --tz        time zone for times that carry none, and for printing (default: Asia/Manila)
  --full      also print event titles (default: busy only)";

struct Args {
    source: String,
    tz: String,
    full: bool,
}

fn main() -> ExitCode {
    let args = match parse_args(std::env::args().skip(1)) {
        Ok(args) => args,
        Err(message) if message.is_empty() => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Err(message) => {
            eprintln!("error: {message}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match dry_run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

/// An empty `Err` means `--help`.
fn parse_args(mut args: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut dry_run = false;
    let mut full = false;
    let mut tz = "Asia/Manila".to_owned();
    let mut source = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => return Err(String::new()),
            "--dry-run" => dry_run = true,
            "--full" => full = true,
            "--tz" => {
                tz = args
                    .next()
                    .ok_or("--tz needs a zone name, e.g. Asia/Manila")?
            }
            flag if flag.starts_with('-') => return Err(format!("unknown option `{flag}`")),
            other => {
                if source.replace(other.to_owned()).is_some() {
                    return Err("give one source at a time".into());
                }
            }
        }
    }
    if !dry_run {
        return Err("only --dry-run is supported so far".into());
    }
    let source = source.ok_or("missing the calendar file or link")?;
    Ok(Args { source, tz, full })
}

fn dry_run(args: &Args) -> Result<(), Box<dyn Error>> {
    let mut config = SourceConfig::new(
        "dry-run",
        SourceKind::Ics,
        SourceUrl::new(args.source.as_str()),
        0,
        &args.tz,
    )?;
    if args.full {
        config.detail = DetailLevel::Full;
    }

    let is_url = args.source.starts_with("https://") || args.source.starts_with("http://");
    let bytes = if is_url {
        download(&config)?
    } else {
        read_file(&args.source, &config)?
    };

    let report = IcsSource.parse_report(&bytes, &config, Utc::now())?;
    let mut events = report.events;
    events.sort_by_key(|e| e.start);

    let tz = config.fallback_tz;
    for e in &events {
        let start = e.start.with_timezone(&tz);
        let end = e.end.with_timezone(&tz);
        let when = if e.all_day {
            let days = (end.date_naive() - start.date_naive()).num_days();
            if days > 1 {
                format!("{}  all day ({days} days)", start.format("%a %Y-%m-%d"))
            } else {
                format!("{}  all day", start.format("%a %Y-%m-%d"))
            }
        } else if start.date_naive() == end.date_naive() {
            format!(
                "{}–{}",
                start.format("%a %Y-%m-%d %H:%M"),
                end.format("%H:%M")
            )
        } else {
            format!(
                "{} – {}",
                start.format("%a %Y-%m-%d %H:%M"),
                end.format("%a %Y-%m-%d %H:%M")
            )
        };
        let status = match e.status {
            EventStatus::Confirmed => "",
            EventStatus::Tentative => "  [tentative]",
            EventStatus::Cancelled => "  [cancelled, does not block]",
        };
        let title = e
            .detail
            .as_ref()
            .and_then(|d| d.title.as_deref())
            .map(|t| format!("  {t}"))
            .unwrap_or_default();
        println!("{when}{status}{title}");
    }

    let blocking = events.iter().filter(|e| e.blocks_time()).count();
    println!();
    println!(
        "{} events ({blocking} block time), {} skipped as unreadable",
        events.len(),
        report.skipped
    );
    println!(
        "window: last {} days to next {} days, times in {tz}; nothing was written",
        config.limits.lookback_days, config.limits.horizon_days
    );
    Ok(())
}

fn read_file(path: &str, config: &SourceConfig) -> Result<Vec<u8>, Box<dyn Error>> {
    // Check the size before reading, so a huge file is refused instead of loaded.
    let len = std::fs::metadata(path)?.len();
    config
        .limits
        .check_bytes(usize::try_from(len).unwrap_or(usize::MAX))?;
    Ok(std::fs::read(path)?)
}

#[cfg(feature = "fetch")]
fn download(config: &SourceConfig) -> Result<Vec<u8>, Box<dyn Error>> {
    use moreinlaw_calendar_sync::SyncState;
    use moreinlaw_calendar_sync::fetch::{Fetched, client, fetch};

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let fetched = runtime.block_on(fetch(
        &client(),
        &config.url,
        &SyncState::default(),
        &config.limits,
    ))?;
    match fetched {
        Fetched::Body { bytes, .. } => Ok(bytes),
        // No validators were sent, so a 304 here means a broken server.
        Fetched::NotModified => Err("source answered 304 Not Modified to a plain request".into()),
    }
}

#[cfg(not(feature = "fetch"))]
fn download(_config: &SourceConfig) -> Result<Vec<u8>, Box<dyn Error>> {
    Err("this build has no `fetch` feature; save the calendar to a file and pass that".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Args, String> {
        parse_args(args.iter().map(|s| s.to_string()))
    }

    #[test]
    fn dry_run_with_defaults() {
        let a = parse(&["--dry-run", "cal.ics"]).unwrap();
        assert_eq!(a.source, "cal.ics");
        assert_eq!(a.tz, "Asia/Manila");
        assert!(!a.full);
    }

    #[test]
    fn tz_and_full_in_any_order() {
        let a = parse(&["--full", "cal.ics", "--tz", "America/New_York", "--dry-run"]).unwrap();
        assert_eq!(a.source, "cal.ics");
        assert_eq!(a.tz, "America/New_York");
        assert!(a.full);
    }

    #[test]
    fn bad_arguments_are_errors() {
        assert!(parse(&["cal.ics"]).is_err()); // no --dry-run
        assert!(parse(&["--dry-run"]).is_err()); // no source
        assert!(parse(&["--dry-run", "a.ics", "b.ics"]).is_err());
        assert!(parse(&["--dry-run", "--tz"]).is_err());
        assert!(parse(&["--dry-run", "--bogus", "a.ics"]).is_err());
    }

    #[test]
    fn help_is_an_empty_error() {
        assert_eq!(parse(&["--help"]).err(), Some(String::new()));
    }
}

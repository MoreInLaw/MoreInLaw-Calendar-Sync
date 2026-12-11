//! Command-line tool. For now only `--dry-run`: read one ICS source (a file or an `https://`
//! link) and print the busy blocks it would import. With `--watch`, a link is synced on an
//! interval into memory and each run's changes are printed. Nothing is written anywhere.
//! Push mode (FR-6) comes later.

use std::error::Error;
use std::process::ExitCode;

use chrono::Utc;
use chrono_tz::Tz;
use moreinlaw_calendar_sync::{
    DetailLevel, EventStatus, ExternalEvent, IcsSource, SourceConfig, SourceKind, SourceUrl,
};

const USAGE: &str = "\
usage: moreinlaw-calendar-sync --dry-run <file.ics | https://...> [--tz <zone>] [--full] [--watch <minutes>]

  --dry-run   read the source and print what would be imported; nothing is written
  --tz        time zone for times that carry none, and for printing (default: Asia/Manila)
  --full      also print event titles (default: busy only)
  --watch     links only: sync every <minutes> (1-1440) in memory and print what changed;
              Ctrl-C to stop";

struct Args {
    source: String,
    tz: String,
    full: bool,
    watch: Option<u64>,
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
    let result = match args.watch {
        Some(minutes) => watch(&args, minutes),
        None => dry_run(&args),
    };
    match result {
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
    let mut watch = None;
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
            "--watch" => {
                let minutes = args
                    .next()
                    .and_then(|raw| raw.parse::<u64>().ok())
                    .filter(|m| (1..=1440).contains(m))
                    .ok_or("--watch needs a number of minutes from 1 to 1440, e.g. 5")?;
                watch = Some(minutes);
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
    if watch.is_some() && !is_url(&source) {
        return Err("--watch needs an https:// link; a file never changes on its own".into());
    }
    Ok(Args {
        source,
        tz,
        full,
        watch,
    })
}

fn is_url(source: &str) -> bool {
    source.starts_with("https://") || source.starts_with("http://")
}

fn config(args: &Args) -> Result<SourceConfig, Box<dyn Error>> {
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
    Ok(config)
}

fn dry_run(args: &Args) -> Result<(), Box<dyn Error>> {
    let config = config(args)?;
    let bytes = if is_url(&args.source) {
        download(&config)?
    } else {
        read_file(&args.source, &config)?
    };

    let report = IcsSource.parse_report(&bytes, &config, Utc::now())?;
    let mut events = report.events;
    events.sort_by_key(|e| e.start);

    let tz = config.fallback_tz;
    for e in &events {
        println!("{}", describe(e, tz));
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

/// One line for one event: when, status and (in full-detail mode) title, in `tz`.
fn describe(e: &ExternalEvent, tz: Tz) -> String {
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
    format!("{when}{status}{title}")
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

/// Runs the real sync loop against a `MemoryStore`: the first round lists every block, later
/// rounds print `not modified`, what changed, or the error and how many blocks were kept.
#[cfg(feature = "fetch")]
fn watch(args: &Args, minutes: u64) -> Result<(), Box<dyn Error>> {
    use moreinlaw_calendar_sync::fetch::client;
    use moreinlaw_calendar_sync::{MemoryStore, Store, SyncOutcome, sync_source};

    let config = config(args)?;
    let tz = config.fallback_tz;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let client = client();
    let store = MemoryStore::new();

    println!("syncing every {minutes} min, times in {tz}; kept in memory only (Ctrl-C to stop)");
    loop {
        let stamp = Utc::now().with_timezone(&tz).format("%Y-%m-%d %H:%M:%S");
        match runtime.block_on(sync_source(&client, &config, &store)) {
            Ok(SyncOutcome::NotModified) => println!("{stamp}  not modified"),
            Ok(SyncOutcome::Updated { changes }) => {
                println!(
                    "{stamp}  +{} ~{} -{}",
                    changes.added.len(),
                    changes.changed.len(),
                    changes.removed.len()
                );
                for (mark, list) in [
                    ("+", &changes.added),
                    ("~", &changes.changed),
                    ("-", &changes.removed),
                ] {
                    let mut list: Vec<_> = list.iter().collect();
                    list.sort_by_key(|e| e.start);
                    for e in list {
                        println!("    {mark} {}", describe(e, tz));
                    }
                }
            }
            Err(e) => {
                let kept = runtime.block_on(store.load_blocks(&config.id))?.len();
                println!("{stamp}  error: {e}; keeping {kept} blocks from the last good run");
            }
        }
        std::thread::sleep(std::time::Duration::from_secs(minutes * 60));
    }
}

#[cfg(not(feature = "fetch"))]
fn watch(_args: &Args, _minutes: u64) -> Result<(), Box<dyn Error>> {
    Err("this build has no `fetch` feature, so --watch is not available".into())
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

    #[test]
    fn watch_needs_a_link_and_minutes() {
        let a = parse(&["--dry-run", "https://x.test/cal.ics", "--watch", "5"]).unwrap();
        assert_eq!(a.watch, Some(5));
        assert_eq!(parse(&["--dry-run", "cal.ics"]).unwrap().watch, None);

        assert!(parse(&["--dry-run", "cal.ics", "--watch", "5"]).is_err()); // file, not link
        assert!(parse(&["--dry-run", "https://x.test/cal.ics", "--watch"]).is_err());
        assert!(parse(&["--dry-run", "https://x.test/cal.ics", "--watch", "0"]).is_err());
        assert!(parse(&["--dry-run", "https://x.test/cal.ics", "--watch", "soon"]).is_err());
    }
}

# MoreInLaw-Calendar-Sync

Shows a law firm's existing calendar inside MoreInLaw. The firm keeps its calendar where it is
(Google Calendar, Outlook, its own website); this crate reads it and turns each appointment into a
busy block on every MoreInLaw instance the firm or lawyer is connected to. Clients booking on
MoreInLaw web or the mobile app then can't pick a time the lawyer is already taken.

By default it only **reads** the firm's calendar. A firm can opt in to **two-way** sync, which also
writes MoreInLaw's own bookings into a calendar the firm has authorised. Even then it never edits or
deletes an event the firm created.

The full model, requirements and open decisions are in [`REQUIREMENTS.md`](REQUIREMENTS.md).

## How it fits

```
                         default: read only
Firm's calendar  ────────────────────────────►  MoreInLaw instance database ──► web + mobile
(ICS link, CSV, JSON)  ◄──────────────────────  (two-way only: MoreInLaw's own bookings)
```

- **Pull mode (default).** MoreInLaw-Online's backend uses this crate as a library and fetches the
  firm's calendar link on a schedule (default every 5 minutes). The firm only pastes a link into
  its settings. Each connected instance pulls on its own.
- **Push mode.** A command-line tool, `moreinlaw-calendar-sync`, for calendars that can't be reached
  from the internet. The firm runs it and it sends blocks to each instance.

Synced events land in the instance's **database**, not only on Nostr, because the mobile app's
built-in booking and calendar screens read only the database.

## What it guarantees

- **Read-only unless two-way is on.** A default build contains no code that writes to an outside
  calendar.
- **One owner per event.** An event is only ever changed by the system that created it. MoreInLaw's
  own events carry an origin marker (`{booking-id}.{instance-host}@moreinlaw`), so they are never
  imported back as busy blocks.
- **Busy-only by default.** Only start and end times reach the instance. Titles and meeting links
  are kept only if the firm opts in.
- **Safe on failure.** An unchanged calendar causes no changes. A calendar that goes unreachable
  keeps its last good blocks and shows a "last synced" warning instead of clearing the lawyer's
  schedule.
- **Private.** Calendar links are treated as passwords. Errors and logs never contain links, event
  titles or client names.
- **No database code.** The caller supplies storage by implementing the `Store` trait.

## Features

| Feature | Default | Adds |
|---|---|---|
| `fetch` | yes | Fetching calendars over HTTP (respects `ETag` / `Last-Modified`) |
| `kernel` | yes | Mapping blocks onto MoreInLaw's 50-minute slots using `moreinlaw-kernel` |
| `sync` | no | Two-way: write adapters (CalDAV first; Google Calendar and Strapi planned) |

```toml
moreinlaw-calendar-sync = "0.1"
# two-way:
moreinlaw-calendar-sync = { version = "0.1", features = ["sync"] }
```

## Modules

| Module | Holds |
|---|---|
| `event` | `ExternalEvent`: one busy window in UTC, with optional `Detail` (title, link) |
| `origin` | `OriginMarker` and `is_moreinlaw_origin`: recognising events MoreInLaw wrote itself |
| `mapping` | `SourceConfig` (one calendar mapped to one lawyer), `DetailLevel`, time-zone conversion |
| `source` | `ReadSource`, the trait every reader (ICS, CSV, JSON) implements |
| `recurrence` | Expanding repeating events over the next 90 days |
| `diff` | `diff` and `Changes`: what to add, change or remove since the last run |
| `store` | `Store`, the storage trait the caller implements, and `MemoryStore` for tests and dry runs |
| `limits` | `Limits`: caps on feed size, event count and repeats |
| `error` | `Error` and `Result` |

## Status

0.1.0, early. Working: the ICS reader (Google Calendar, Outlook) with repeating events,
HTTP fetching with caching and size limits, diffing, the in-memory store, and the
`--dry-run` command. Not yet built: the CSV and JSON readers, slot mapping, the sync run, push
mode and the two-way writers. Expect the API to change before 1.0.

## Tests

```bash
cargo test
cargo test --all-features
```

## Command line

Only `--dry-run` exists so far. It reads one ICS calendar and prints the busy blocks it would
import, writing nothing:
```bash
    moreinlaw-calendar-sync --dry-run calendar.ics
    moreinlaw-calendar-sync --dry-run "https://calendar.google.com/calendar/ical/.../basic.ics" --tz Asia/Manila
```

`--full` also prints event titles. A secret calendar link typed on the command line ends up in
your shell history, so prefer a downloaded file for private calendars.

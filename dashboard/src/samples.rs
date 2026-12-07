//! The panel's numbers over more than five minutes: one sample a minute of how busy the
//! processor and each graphics card were, and how much of the PC's memory and of each card's
//! was in use. They are kept for seven days in `~/.local/state/heron/samples/`, a file a day
//! named by its date in UTC (as the action log tells time), one JSON line a minute, readable by
//! their owner only.
//!
//! Two record them. While the window is open, it does: each sample is the mean of the readings
//! it takes every two seconds in that minute. While it is closed, the user timer
//! `heron-sample.timer` runs `heron --sample` each minute, which reads the memory and the cards
//! once (one `nvidia-smi`: all of it takes about 60 ms of processor time, a tenth of a percent
//! of one core over the minute; the desktop keeps the cards' driver open, so a card that rests
//! stays resting) and tells how busy the processor was since the sample before, from the
//! processor's clock ticks that sample kept. Recording only while the window is open would
//! leave the days mostly empty.
//!
//! Whoever records holds a lock on the folder. The window takes it when it opens and holds it
//! until it closes; the timer takes it only for its one sample, and while the window holds it,
//! it does nothing, not even start `nvidia-smi`. So a minute is written once, and old files
//! are deleted by one writer at a time. A minute nobody recorded stays empty, and the waves
//! show a gap there.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, DirBuilder, File, OpenOptions, TryLockError},
    io::{ErrorKind, Read, Seek, SeekFrom, Write},
    iter,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::PathBuf,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::sources::{gpu, procs};

/// How many minutes of samples are kept: seven days.
pub const KEPT: u64 = 7 * DAY;
const DAY: u64 = 24 * 60;
/// How much of the end of a day's file holds its last line, with room to spare.
const TAIL: u64 = 4096;

/// How far back the panel's waves reach.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Span {
    /// The last five minutes, from what the window holds itself: a reading every two seconds.
    #[default]
    Live,
    Hour,
    Day,
    Week,
}

impl Span {
    pub const ALL: [Span; 4] = [Span::Live, Span::Hour, Span::Day, Span::Week];

    pub fn minutes(self) -> u64 {
        match self {
            Span::Live => 5,
            Span::Hour => 60,
            Span::Day => DAY,
            Span::Week => KEPT,
        }
    }

    /// What its choice on the panel says.
    pub fn words(self) -> &'static str {
        match self {
            Span::Live => "5 min",
            Span::Hour => "1 h",
            Span::Day => "24 h",
            Span::Week => "7 days",
        }
    }

    /// The span in a sentence: "Nothing was recorded in the last hour."
    pub fn in_words(self) -> &'static str {
        match self {
            Span::Live => "the last 5 minutes",
            Span::Hour => "the last hour",
            Span::Day => "the last 24 hours",
            Span::Week => "the last 7 days",
        }
    }

    /// The times under the waves, the same distance apart, the oldest first.
    pub fn times(self) -> &'static [&'static str] {
        match self {
            Span::Live => &["5 min ago", "4 min", "3 min", "2 min", "1 min", "now"],
            Span::Hour => &["1 h ago", "45 min", "30 min", "15 min", "now"],
            Span::Day => &["24 h ago", "18 h", "12 h", "6 h", "now"],
            Span::Week => &[
                "7 days ago",
                "6 days",
                "5 days",
                "4 days",
                "3 days",
                "2 days",
                "1 day",
                "now",
            ],
        }
    }
}

/// One minute of this PC, as a line of a day's file.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct Sample {
    /// The minute it is of, counted from 1970 in UTC; written as the time it starts,
    /// "2026-11-23T16:31:00Z".
    #[serde(with = "minute_text")]
    pub at: u64,
    pub by: By,
    /// How busy the processor was over the minute, in percent; left out when it cannot be told.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub processor: Option<u8>,
    /// The processor's clock ticks at the end of the minute, working and all: how busy it was
    /// in the next minute is told from them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ticks: Option<[u64; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ram: Option<Memory>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cards: Vec<Card>,
}

/// A memory in use and all of it, in MiB.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
pub struct Memory {
    pub used: u64,
    pub total: u64,
}

/// A graphics card: its number, how busy it was in percent, and its memory in use and all of
/// it, in MiB.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
pub struct Card {
    pub card: u32,
    pub busy: u8,
    pub used: u64,
    pub total: u64,
}

/// Who recorded a sample: the window, as the mean of its readings over the minute, or the
/// timer, from one reading at the minute's end.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum By {
    Window,
    Timer,
}

/// A minute as the time it starts, in the words of the action log.
mod minute_text {
    use std::time::{Duration, UNIX_EPOCH};

    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    pub fn serialize<S: Serializer>(at: &u64, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(&humantime::format_rfc3339_seconds(
            UNIX_EPOCH + Duration::from_secs(at * 60),
        ))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
        let text = String::deserialize(deserializer)?;
        let time = humantime::parse_rfc3339(&text).map_err(D::Error::custom)?;
        Ok(super::minute_of(time))
    }
}

/// The minute `time` is in, counted from 1970.
pub fn minute_of(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs() / 60)
}

/// The name of the file of the day `minute` is in: "2026-11-23.jsonl".
fn file_name(minute: u64) -> String {
    let midnight = UNIX_EPOCH + Duration::from_secs(minute / DAY * DAY * 60);
    format!(
        "{}.jsonl",
        &humantime::format_rfc3339_seconds(midnight).to_string()[..10]
    )
}

/// Where the samples are kept: a folder with a file a day.
pub struct Store {
    dir: PathBuf,
}

impl Store {
    pub fn real() -> Result<Self> {
        Ok(Self {
            dir: heron_core::state_dir()?.join("samples"),
        })
    }

    /// Takes the lock that whoever records holds, making the folder first. `None` while
    /// another holds it. The lock is let go when the file it gives is closed.
    fn lock(&self) -> Result<Option<File>> {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.dir)
            .with_context(|| format!("could not create {}", self.dir.display()))?;
        let folder = File::open(&self.dir).with_context(|| format!("could not open {}", self.dir.display()))?;
        match folder.try_lock() {
            Ok(()) => Ok(Some(folder)),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(error)) => Err(error).context("could not lock the samples"),
        }
    }

    /// Adds `sample` to the file of its day in one write, then deletes the days that are all
    /// older than seven days before it. Only called with the lock held.
    fn write(&self, sample: &Sample) -> Result<()> {
        let mut line = serde_json::to_vec(sample)?;
        line.push(b'\n');
        let path = self.dir.join(file_name(sample.at));
        OpenOptions::new()
            .append(true)
            .create(true)
            .mode(0o600)
            .open(&path)
            .and_then(|mut file| file.write_all(&line))
            .with_context(|| format!("could not write to {}", path.display()))?;
        for (first, path) in self.days()? {
            if first + DAY + KEPT <= sample.at {
                fs::remove_file(&path).with_context(|| format!("could not delete {}", path.display()))?;
            }
        }
        Ok(())
    }

    /// Each day kept, by its first minute, with its file, the oldest first.
    fn days(&self) -> Result<Vec<(u64, PathBuf)>> {
        let entries = match fs::read_dir(&self.dir) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            entries => entries.with_context(|| format!("could not read {}", self.dir.display()))?,
        };
        let mut days: Vec<(u64, PathBuf)> = entries
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name();
                let day = name.to_str()?.strip_suffix(".jsonl")?;
                let midnight = humantime::parse_rfc3339(&format!("{day}T00:00:00Z")).ok()?;
                Some((minute_of(midnight), entry.path()))
            })
            .collect();
        days.sort();
        Ok(days)
    }

    /// The samples of the minutes from `since` up to `until`, one a minute, the oldest first.
    /// Of a minute written twice the last counts. A line that cannot be read, such as one being
    /// written, is left out.
    pub fn read(&self, since: u64, until: u64) -> Result<Vec<Sample>> {
        let mut by_minute = BTreeMap::new();
        for (first, path) in self.days()? {
            if first + DAY <= since || first >= until {
                continue;
            }
            let text = match fs::read_to_string(&path) {
                // Deleted by a writer since the folder was read.
                Err(error) if error.kind() == ErrorKind::NotFound => continue,
                text => text.with_context(|| format!("could not read {}", path.display()))?,
            };
            for sample in text
                .lines()
                .filter_map(|line| serde_json::from_str::<Sample>(line).ok())
            {
                if (since..until).contains(&sample.at) {
                    by_minute.insert(sample.at, sample);
                }
            }
        }
        Ok(by_minute.into_values().collect())
    }

    /// The sample written last: the last whole line of the newest day.
    fn newest(&self) -> Option<Sample> {
        let (_, path) = self.days().ok()?.pop()?;
        let mut file = File::open(path).ok()?;
        let length = file.metadata().ok()?.len();
        file.seek(SeekFrom::Start(length.saturating_sub(TAIL))).ok()?;
        let mut tail = Vec::new();
        file.read_to_end(&mut tail).ok()?;
        String::from_utf8_lossy(&tail)
            .lines()
            .rev()
            .find_map(|line| serde_json::from_str(line).ok())
    }
}

/// What the window read at one look, every two seconds.
#[derive(Default)]
pub struct Reading {
    /// How busy the processor was since the look before, in percent.
    pub processor: Option<u8>,
    /// The processor's clock ticks now, working and all.
    pub ticks: Option<[u64; 2]>,
    pub ram: Option<Memory>,
    pub cards: Vec<Card>,
}

/// A sum and how many were added to it, for a mean.
#[derive(Clone, Copy, Default)]
struct Mean {
    sum: u64,
    count: u64,
}

impl Mean {
    fn add(&mut self, value: u64) {
        self.sum += value;
        self.count += 1;
    }

    /// The mean, to the nearest whole number; `None` when nothing was added.
    fn get(self) -> Option<u64> {
        (self.count > 0).then(|| (self.sum + self.count / 2) / self.count)
    }
}

/// The readings of one minute so far.
struct Gathering {
    minute: u64,
    processor: Mean,
    ram: Mean,
    ram_total: Option<u64>,
    /// Each card by its number: how busy, its memory in use, and all of it.
    cards: BTreeMap<u32, (Mean, Mean, u64)>,
}

impl Gathering {
    fn new(minute: u64) -> Self {
        Self {
            minute,
            processor: Mean::default(),
            ram: Mean::default(),
            ram_total: None,
            cards: BTreeMap::new(),
        }
    }

    fn add(&mut self, reading: &Reading) {
        if let Some(busy) = reading.processor {
            self.processor.add(busy.into());
        }
        if let Some(ram) = reading.ram {
            self.ram.add(ram.used);
            self.ram_total = Some(ram.total);
        }
        for card in &reading.cards {
            let (busy, used, total) = self.cards.entry(card.card).or_default();
            busy.add(card.busy.into());
            used.add(card.used);
            *total = card.total;
        }
    }

    /// The minute as a sample; `ticks` are the processor's at its end.
    fn sample(&self, ticks: Option<[u64; 2]>) -> Sample {
        Sample {
            at: self.minute,
            by: By::Window,
            processor: self.processor.get().map(|busy| busy.min(100) as u8),
            ticks,
            ram: self
                .ram
                .get()
                .zip(self.ram_total)
                .map(|(used, total)| Memory { used, total }),
            cards: self
                .cards
                .iter()
                .filter_map(|(&card, (busy, used, total))| {
                    Some(Card {
                        card,
                        busy: busy.get()?.min(100) as u8,
                        used: used.get()?,
                        total: *total,
                    })
                })
                .collect(),
        }
    }
}

/// The window's own recording: a sample a minute, the mean of what it read in that minute.
pub struct Recorder {
    store: Store,
    /// The lock on the folder, while this window is the one that records. When another
    /// window holds it, this one tries again at the end of each minute.
    held: Option<File>,
    gathering: Option<Gathering>,
}

impl Recorder {
    /// Records into `store`. Its lock is taken at once when it is free, so that the timer
    /// leaves the minutes to the window from now on.
    pub fn new(store: Store) -> Self {
        let held = store.lock().ok().flatten();
        Self {
            store,
            held,
            gathering: None,
        }
    }

    /// Adds what was read `now`. When `now` is in a new minute, the minute before is written
    /// down first, and this says so: `true`.
    pub fn add(&mut self, now: SystemTime, reading: Reading) -> bool {
        let minute = minute_of(now);
        if let Some(gathering) = self.gathering.as_mut().filter(|gathering| gathering.minute == minute) {
            gathering.add(&reading);
            return false;
        }
        let mut next = Gathering::new(minute);
        next.add(&reading);
        let Some(done) = self.gathering.replace(next) else {
            return false;
        };
        if self.held.is_none() {
            self.held = self.store.lock().ok().flatten();
        }
        if self.held.is_some()
            && let Err(error) = self.store.write(&done.sample(reading.ticks))
        {
            eprintln!("heron: could not record the last minute: {error:#}");
        }
        true
    }
}

/// `heron --sample`, which the timer runs each minute: a sample of the minute that has just
/// ended, unless the window records.
pub fn take() -> Result<()> {
    let store = Store::real()?;
    take_with(
        &store,
        SystemTime::now(),
        || {
            let cards = gpu::cards_now().unwrap_or_default();
            (reading_from_cards(&cards), cards)
        },
        |cards| {
            let cards = cards.unwrap_or_else(|| gpu::cards_now().unwrap_or_default());
            crate::status::write_from_sample(&cards);
        },
    )?;
    Ok(())
}

/// Records into `store` the minute before the one `now` is in, from what `read` reads, and
/// says whether a sample was written. While another holds the lock, it reads and writes nothing
/// and skips `after`. When the lock is taken, `after` runs while the lock is still held, even
/// when that minute was already written (for example by a window that closed seconds before).
fn take_with<T>(
    store: &Store,
    now: SystemTime,
    read: impl FnOnce() -> (Reading, T),
    after: impl FnOnce(Option<T>),
) -> Result<bool> {
    let Some(_held) = store.lock()? else {
        return Ok(false);
    };
    let minute = minute_of(now);
    let at = minute.saturating_sub(1);
    let newest = store.newest();
    let (wrote, extra) = if newest.as_ref().is_some_and(|sample| sample.at >= at) {
        (false, None)
    } else {
        let (reading, extra) = read();
        store.write(&timed(minute, reading, newest))?;
        (true, Some(extra))
    };
    after(extra);
    Ok(wrote)
}

#[cfg(test)]
fn take_into(store: &Store, now: SystemTime, read: impl FnOnce() -> Reading) -> Result<bool> {
    take_with(store, now, || (read(), ()), |_| {})
}

/// One look at the processor's clock, the memory and the cards, keeping each card's own number.
fn reading_from_cards(cards: &[gpu::Now]) -> Reading {
    Reading {
        processor: None,
        ticks: procs::processor().map(|(worked, all)| [worked, all]),
        ram: procs::memory().map(|(used, total)| Memory { used, total }),
        cards: cards
            .iter()
            .map(|told| Card {
                card: told.index,
                busy: told.busy_percent.min(100),
                used: told.used_mib,
                total: told.total_mib,
            })
            .collect(),
    }
}

/// The timer's sample of the minute before `minute`, from one `reading` at its end. How busy
/// the processor was is told from the ticks of the sample written last, `newest`, when that
/// one is of the minute before; else it is not known.
fn timed(minute: u64, reading: Reading, newest: Option<Sample>) -> Sample {
    let at = minute.saturating_sub(1);
    let then = newest
        .filter(|newest| newest.at + 1 == at)
        .and_then(|newest| newest.ticks);
    let processor = then
        .zip(reading.ticks)
        .filter(|([_, all_then], [_, all])| all > all_then)
        .map(|([worked_then, all_then], [worked, all])| {
            (worked.saturating_sub(worked_then) * 100 / (all - all_then)).min(100) as u8
        });
    Sample {
        at,
        by: By::Timer,
        processor,
        ticks: reading.ticks,
        ram: reading.ram,
        cards: reading.cards,
    }
}

/// One wave over a span: a value a minute in percent, the oldest first; `None` for a minute
/// nothing was recorded in.
#[derive(Clone, PartialEq, Debug)]
pub struct Series {
    /// The graphics card it is of; `None` for the processor or the PC's memory.
    pub card: Option<u32>,
    pub values: Vec<Option<f32>>,
}

/// What the panel draws over a span longer than five minutes: how busy the processor and each
/// card were, and how full the PC's memory and each card's.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Spread {
    pub busy: Vec<Series>,
    pub memory: Vec<Series>,
}

impl Spread {
    /// Whether nothing at all was recorded over it.
    pub fn is_empty(&self) -> bool {
        self.busy
            .iter()
            .chain(&self.memory)
            .all(|series| series.values.iter().all(Option::is_none))
    }
}

/// The waves of the `minutes` before the minute `until`, from `samples`.
pub fn spread(samples: &[Sample], until: u64, minutes: u64) -> Spread {
    let since = until.saturating_sub(minutes);
    let within: Vec<&Sample> = samples
        .iter()
        .filter(|sample| (since..until).contains(&sample.at))
        .collect();
    let cards: BTreeSet<u32> = within
        .iter()
        .flat_map(|sample| sample.cards.iter().map(|card| card.card))
        .collect();
    let series = |card: Option<u32>, value: &dyn Fn(&Sample) -> Option<f32>| {
        let mut values = vec![None; minutes as usize];
        for sample in &within {
            values[(sample.at - since) as usize] = value(sample);
        }
        Series { card, values }
    };
    let of = |sample: &Sample, card: u32| sample.cards.iter().find(|told| told.card == card).copied();
    let share = |used: u64, total: u64| (total > 0).then(|| (used as f32 * 100.0 / total as f32).min(100.0));
    Spread {
        busy: iter::once(series(None, &|sample| sample.processor.map(f32::from)))
            .chain(
                cards
                    .iter()
                    .map(|&card| series(Some(card), &|sample| of(sample, card).map(|told| f32::from(told.busy)))),
            )
            .collect(),
        memory: iter::once(series(None, &|sample| {
            sample.ram.and_then(|ram| share(ram.used, ram.total))
        }))
        .chain(cards.iter().map(|&card| {
            series(Some(card), &|sample| {
                of(sample, card).and_then(|told| share(told.used, told.total))
            })
        }))
        .collect(),
    }
}

/// The waves of the `minutes` before the one `now` is in, as the real store has them.
pub fn read_spread(minutes: u64, now: SystemTime) -> Result<Spread> {
    let until = minute_of(now);
    let samples = Store::real()?.read(until.saturating_sub(minutes), until)?;
    Ok(spread(&samples, until, minutes))
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    /// A store in a folder of its own, empty.
    fn store(name: &str) -> Store {
        let dir = heron_core::test_tmp().join(format!("heron-samples-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        Store { dir }
    }

    /// The minute that starts 2026-11-23 at 16:00 UTC, and the time `seconds` after it starts.
    const FOUR_PM: u64 = 29_924_160;
    fn at(seconds: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(FOUR_PM * 60 + seconds)
    }

    fn reading(processor: u8, ram: u64, card_busy: u8, card_used: u64) -> Reading {
        Reading {
            processor: Some(processor),
            ticks: Some([processor.into(), 100]),
            ram: Some(Memory {
                used: ram,
                total: 30_983,
            }),
            cards: vec![Card {
                card: 0,
                busy: card_busy,
                used: card_used,
                total: 11_264,
            }],
        }
    }

    #[test]
    fn a_minute_is_the_mean_of_its_readings_and_is_written_when_the_next_begins() {
        let store = store("mean");
        let mut recorder = Recorder::new(Store { dir: store.dir.clone() });
        assert!(!recorder.add(at(0), reading(10, 1000, 90, 3000)));
        assert!(!recorder.add(at(2), reading(20, 1002, 0, 3002)));
        assert!(!recorder.add(at(58), reading(31, 1003, 3, 3003)));
        assert!(
            store.read(0, u64::MAX).unwrap().is_empty(),
            "nothing before the minute is over"
        );
        assert!(recorder.add(at(60), reading(50, 2000, 50, 5000)));
        let written = store.read(0, u64::MAX).unwrap();
        assert_eq!(
            written,
            [Sample {
                at: FOUR_PM,
                by: By::Window,
                processor: Some(20),
                // The ticks of the first look in the next minute: where the minute ended.
                ticks: Some([50, 100]),
                ram: Some(Memory {
                    used: 1002,
                    total: 30_983
                }),
                cards: vec![Card {
                    card: 0,
                    busy: 31,
                    used: 3002,
                    total: 11_264
                }],
            }]
        );
        let file = store.dir.join("2026-11-23.jsonl");
        let line = fs::read_to_string(&file).unwrap();
        assert!(line.starts_with(r#"{"at":"2026-11-23T16:00:00Z","by":"window","processor":20,"#));
        assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::metadata(&store.dir).unwrap().permissions().mode() & 0o777, 0o700);
        let _ = fs::remove_dir_all(&store.dir);
    }

    #[test]
    fn the_timer_tells_the_processor_from_the_minute_before_and_leaves_it_out_after_a_gap() {
        let before = Sample {
            ticks: Some([1000, 10_000]),
            ..timed(FOUR_PM, Reading::default(), None)
        };
        assert_eq!(before.at, FOUR_PM - 1, "the minute that has just ended");
        let next = Reading {
            ticks: Some([1600, 16_000]),
            ..Reading::default()
        };
        assert_eq!(timed(FOUR_PM + 1, next, Some(before.clone())).processor, Some(10));
        let next = Reading {
            ticks: Some([1600, 16_000]),
            ..Reading::default()
        };
        assert_eq!(
            timed(FOUR_PM + 2, next, Some(before.clone())).processor,
            None,
            "a minute was missed"
        );
        // The PC started again: its clock counts from nothing.
        let next = Reading {
            ticks: Some([10, 100]),
            ..Reading::default()
        };
        assert_eq!(timed(FOUR_PM + 1, next, Some(before)).processor, None);
    }

    #[test]
    fn the_timer_leaves_the_minutes_to_the_window_while_it_records() {
        let store = store("two");
        let window = Recorder::new(Store { dir: store.dir.clone() });
        let unread = || -> Reading { panic!("the timer read the PC while the window records") };
        assert!(!take_into(&store, at(60), unread).unwrap());
        // A second window does not write either while the first one records.
        let mut second = Recorder::new(Store { dir: store.dir.clone() });
        second.add(at(0), reading(10, 1000, 0, 3000));
        assert!(second.add(at(60), reading(10, 1000, 0, 3000)));
        assert!(store.read(0, u64::MAX).unwrap().is_empty());

        // The first window closes: the second one takes over at the end of its minute, and
        // once that one closes too, the timer.
        drop(window);
        assert!(second.add(at(120), reading(40, 1500, 0, 3000)));
        assert!(
            !take_into(&store, at(180), unread).unwrap(),
            "the second window holds it now"
        );
        drop(second);
        assert!(take_into(&store, at(180), || reading(70, 1700, 0, 3000)).unwrap());
        let written: Vec<(u64, By)> = store
            .read(0, u64::MAX)
            .unwrap()
            .iter()
            .map(|sample| (sample.at - FOUR_PM, sample.by))
            .collect();
        assert_eq!(written, [(1, By::Window), (2, By::Timer)]);
        let _ = fs::remove_dir_all(&store.dir);
    }

    #[test]
    fn a_minute_written_twice_counts_once_and_a_cut_line_is_left_out() {
        let store = store("twice");
        let held = store.lock().unwrap().unwrap();
        let sample = |busy| Sample {
            processor: Some(busy),
            ..timed(FOUR_PM + 1, Reading::default(), None)
        };
        store.write(&sample(10)).unwrap();
        store.write(&sample(20)).unwrap();
        let mut file = OpenOptions::new()
            .append(true)
            .open(store.dir.join("2026-11-23.jsonl"))
            .unwrap();
        file.write_all(br#"{"at":"2026-11-23T16:01:00Z","by":"ti"#).unwrap();
        let read = store.read(0, u64::MAX).unwrap();
        assert_eq!(read.len(), 1);
        assert_eq!(read[0].processor, Some(20));
        drop(held);
        let _ = fs::remove_dir_all(&store.dir);
    }

    #[test]
    fn days_older_than_seven_days_are_deleted() {
        let store = store("prune");
        let _held = store.lock().unwrap().unwrap();
        let on = |minute| Sample {
            at: minute,
            ..timed(0, Reading::default(), None)
        };
        // 16:00 on the 23rd, then on each of the seven days after it.
        for day in 0..8 {
            store.write(&on(FOUR_PM + day * DAY)).unwrap();
        }
        assert_eq!(store.days().unwrap().len(), 8);
        // Seven days after the 23rd's last minute, 23:59, that minute is still kept...
        store.write(&on(FOUR_PM + 7 * DAY + 8 * 60 - 1)).unwrap();
        assert!(store.days().unwrap()[0].1.ends_with("2026-11-23.jsonl"));
        // ...and a minute later, the 23rd is gone.
        store.write(&on(FOUR_PM + 7 * DAY + 8 * 60)).unwrap();
        let days = store.days().unwrap();
        assert_eq!(days.len(), 8);
        assert!(days[0].1.ends_with("2026-11-24.jsonl"));
        assert!(days[7].1.ends_with("2026-12-01.jsonl"));
        let _ = fs::remove_dir_all(&store.dir);
    }

    #[test]
    fn a_minute_nothing_was_recorded_in_is_a_gap_in_every_wave() {
        let sample = |minute: u64, cards: Vec<Card>| Sample {
            at: FOUR_PM + minute,
            by: By::Window,
            processor: Some(50),
            ticks: None,
            ram: Some(Memory { used: 512, total: 1024 }),
            cards,
        };
        let card = Card {
            card: 1,
            busy: 80,
            used: 2816,
            total: 11_264,
        };
        let samples = [sample(0, vec![card]), sample(2, vec![]), sample(3, vec![card])];
        let spread = spread(&samples, FOUR_PM + 4, 5);
        let busy: Vec<(Option<u32>, Vec<Option<f32>>)> = spread
            .busy
            .iter()
            .map(|series| (series.card, series.values.clone()))
            .collect();
        // The span reaches a minute before the first sample.
        assert_eq!(
            busy,
            [
                (None, vec![None, Some(50.0), None, Some(50.0), Some(50.0)]),
                (Some(1), vec![None, Some(80.0), None, None, Some(80.0)]),
            ]
        );
        assert_eq!(
            spread.memory[0].values,
            [None, Some(50.0), None, Some(50.0), Some(50.0)]
        );
        assert_eq!(spread.memory[1].values, [None, Some(25.0), None, None, Some(25.0)]);
        assert!(!spread.is_empty());
        assert!(super::spread(&samples, FOUR_PM + 100, 60).is_empty());
    }

    #[test]
    fn the_timer_does_not_overwrite_a_minute_already_written() {
        let store = store("already");
        let mut recorder = Recorder::new(Store { dir: store.dir.clone() });
        recorder.add(at(0), reading(42, 1000, 10, 2000));
        assert!(recorder.add(at(60), reading(50, 1000, 10, 2000)));
        drop(recorder);
        // The window wrote minute FOUR_PM and closed; seconds later the timer runs for the same minute.
        let mut read_called = false;
        let wrote = take_into(&store, at(62), || {
            read_called = true;
            reading(0, 0, 0, 0)
        })
        .unwrap();
        assert!(!wrote && !read_called, "timer overwrote the minute the window wrote");
        let written = store.read(0, u64::MAX).unwrap();
        assert_eq!(written.len(), 1);
        assert_eq!(written[0].processor, Some(42));
        let _ = fs::remove_dir_all(&store.dir);
    }

    #[test]
    fn take_with_holds_lock_across_after_even_when_minute_already_written() {
        let store = store("after-lock");
        let _held = store.lock().unwrap().unwrap();
        // While another holds the lock, `after` must not run.
        let mut after_called = false;
        assert!(!take_with(&store, at(60), || (reading(1, 1, 1, 1), ()), |_| after_called = true).unwrap());
        assert!(!after_called);
        drop(_held);

        // First run writes the sample and runs `after(Some(()))` while still holding the lock.
        let mut saw_wrote = None;
        let mut lock_held_in_after = false;
        assert!(
            take_with(
                &store,
                at(60),
                || (reading(10, 1000, 0, 2000), ()),
                |extra: Option<()>| {
                    saw_wrote = Some(extra.is_some());
                    lock_held_in_after = store.lock().unwrap().is_none();
                }
            )
            .unwrap()
        );
        assert_eq!(saw_wrote, Some(true));
        assert!(lock_held_in_after);

        // Same minute again: skips writing sample, still runs `after(None)` under the lock.
        let mut saw_wrote = None;
        let mut lock_held_in_after = false;
        assert!(
            !take_with(
                &store,
                at(62),
                || panic!("should not re-sample already written minute"),
                |extra: Option<()>| {
                    saw_wrote = Some(extra.is_some());
                    lock_held_in_after = store.lock().unwrap().is_none();
                }
            )
            .unwrap()
        );
        assert_eq!(saw_wrote, Some(false));
        assert!(lock_held_in_after);
        let _ = fs::remove_dir_all(&store.dir);
    }
}

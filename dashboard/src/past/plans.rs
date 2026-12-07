//! How each provider is paid for, and how much of a plan's limits is used.
//!
//! The money a session "cost" is what it would cost at API prices. Whether that is money
//! spent depends on the provider: one paid by plan (a monthly price) is not paid per token,
//! one paid per use is. The user's answer is kept in `~/.config/heron/plans`, one line per
//! provider, which they can change. The limits of a plan are read from OMP, which writes a
//! reading of them about every hour (`usage_history` in `~/.omp/agent/agent.db`).

use std::{
    fs,
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::SystemTime,
};

use anyhow::{Context, Result};

use super::{index::open_store, time_of};

/// How a provider is paid for.
#[derive(Clone, PartialEq, Debug)]
pub enum Plan {
    /// A plan at a price a month: what its sessions cost is "at API prices", not spent.
    Monthly { name: String, dollars: f64 },
    /// Every token is paid for: what its sessions cost is money spent.
    PerUse,
}

/// The plan of each provider, by the name the programs give the provider (`anthropic`).
#[derive(Clone, PartialEq, Default, Debug)]
pub struct Plans(pub Vec<(String, Plan)>);

/// The file as it is first written: the user's answer of 2026-11-23.
const FIRST: &str = "\
# How each provider is paid for; Heron's Usage page compares what was used with it.
# One line each: `<provider> plan <dollars a month> <name of the plan>` or `<provider> per-use`.
anthropic plan 100 Claude Max
deepseek per-use
google per-use
";

impl Plans {
    /// Where they are kept: `~/.config/heron/plans`.
    pub fn file() -> Option<PathBuf> {
        Some(crate::look::config_dir()?.join("plans"))
    }

    /// The plans in `file`. A missing file is written first, with the user's answer.
    pub fn load(file: &Path) -> Result<Plans> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        if !file.exists() {
            if let Some(folder) = file.parent() {
                fs::create_dir_all(folder).with_context(|| format!("could not make {}", folder.display()))?;
            }
            let name = file.file_name().and_then(|n| n.to_str()).unwrap_or("plans");
            let tmp = file.with_file_name(format!(
                ".{name}.tmp.{}.{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let write_result = (|| -> std::io::Result<()> {
                let mut new = fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(&tmp)?;
                new.write_all(FIRST.as_bytes())?;
                drop(new);
                match fs::hard_link(&tmp, file) {
                    Ok(()) => Ok(()),
                    Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
                    Err(err) => Err(err),
                }
            })();
            let _ = fs::remove_file(&tmp);
            write_result.with_context(|| format!("could not write {}", file.display()))?;
        }
        let text = fs::read_to_string(file).with_context(|| format!("could not read {}", file.display()))?;
        Ok(Plans::parse(&text))
    }

    /// The plans in the text of the file. A line that cannot be read is passed over.
    pub fn parse(text: &str) -> Plans {
        let plans = text.lines().filter_map(|line| {
            let line = line.trim();
            if line.starts_with('#') {
                return None;
            }
            let mut words = line.split_whitespace();
            let provider = words.next()?.to_ascii_lowercase();
            let plan = match words.next()? {
                "per-use" => Plan::PerUse,
                "plan" => {
                    let dollars: f64 = words.next()?.trim_start_matches('$').parse().ok()?;
                    if !dollars.is_finite() || dollars < 0.0 {
                        return None;
                    }
                    let name = words.collect::<Vec<_>>().join(" ");
                    Plan::Monthly { name, dollars }
                }
                _ => return None,
            };
            Some((provider, plan))
        });
        Plans(plans.collect())
    }

    /// The plan of `provider`, if the file names it.
    pub fn of(&self, provider: &str) -> Option<&Plan> {
        self.0
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(provider))
            .map(|(_, plan)| plan)
    }
}

/// How much of one limit of a plan is used, as OMP last read it.
#[derive(Clone, PartialEq, Debug)]
pub struct Dial {
    pub provider: String,
    /// OMP's name for the limit: `anthropic:5h`, `anthropic:7d:fable`, `deepseek:balance`;
    /// some providers' have no `provider:` in front (muse-code's `300m`).
    pub limit: String,
    /// "Claude 5 Hour", "Claude 7 Day (Fable)", "Balance".
    pub label: String,
    /// "5 Hour", "7 Day", "balance".
    pub window: Option<String>,
    /// From 0 to 1.
    pub used: Option<f64>,
    /// `ok`, or `warning` near the limit.
    pub status: Option<String>,
    /// When the window starts again.
    pub resets: Option<SystemTime>,
    /// When OMP read it: the dial is as old as this.
    pub read_at: SystemTime,
}

/// The newest reading of each limit OMP keeps in `agent_db`. Only the columns about limits
/// are read: the same file holds credentials.
///
/// The table is read without its indexes, and a row counts only when it has the types of a
/// reading. On this PC the file is damaged (`PRAGMA quick_check`, 2026-11-23: a page shared
/// by two tables, indexes with the wrong number of entries): a search through an index fails,
/// and a plain read meets rows of other tables among the readings. Each of those tables has
/// in the place of `recorded_at`, `provider` or `limit_id` a value of another type, or none,
/// so none of their rows passes; the credentials' (`auth_credentials`) has text where
/// `recorded_at` is.
pub fn dials(agent_db: &Path) -> Result<Vec<Dial>> {
    let db = open_store(agent_db)?;
    // SQLite takes the other columns from the row with the greatest `recorded_at`.
    let mut newest = db.prepare(
        "SELECT provider, limit_id, label, window_label, used_fraction, status, resets_at, max(recorded_at)
         FROM usage_history NOT INDEXED
         WHERE typeof(recorded_at) = 'integer' AND typeof(provider) = 'text' AND typeof(limit_id) = 'text'
           AND typeof(label) = 'text' AND typeof(used_fraction) IN ('real', 'integer', 'null')
           AND typeof(resets_at) IN ('integer', 'null') AND typeof(window_label) IN ('text', 'null')
           AND typeof(status) IN ('text', 'null')
         GROUP BY provider, limit_id ORDER BY provider, label",
    )?;
    let dials = newest.query_map([], |row| {
        Ok(Dial {
            provider: row.get(0)?,
            limit: row.get(1)?,
            label: row.get(2)?,
            window: row.get(3)?,
            used: row.get(4)?,
            status: row.get(5)?,
            resets: row.get::<_, Option<i64>>(6)?.map(time_of),
            read_at: time_of(row.get(7)?),
        })
    })?;
    Ok(dials.collect::<rusqlite::Result<_>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn the_first_file_holds_the_user_s_answer() {
        let folder = heron_core::test_tmp().join(format!("heron-plans-{}", heron_core::random_hex(12).unwrap()));
        let file = folder.join("plans");
        let plans = Plans::load(&file).unwrap();
        assert_eq!(
            plans.of("Anthropic"),
            Some(&Plan::Monthly {
                name: "Claude Max".into(),
                dollars: 100.0
            })
        );
        assert_eq!(plans.of("deepseek"), Some(&Plan::PerUse));
        assert_eq!(plans.of("google"), Some(&Plan::PerUse));
        assert_eq!(plans.of("muse-code"), None);
        assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        // Changed by hand, it is read as it is, and not written again.
        fs::write(&file, "anthropic plan $200 Claude Max 20x\nbroken line\n").unwrap();
        let changed = Plans::load(&file).unwrap();
        assert_eq!(changed.0.len(), 1);
        assert_eq!(
            changed.of("anthropic"),
            Some(&Plan::Monthly {
                name: "Claude Max 20x".into(),
                dollars: 200.0
            })
        );
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_dial_is_the_newest_reading_of_its_limit() {
        let folder = heron_core::test_tmp().join(format!("heron-dials-{}", heron_core::random_hex(12).unwrap()));
        fs::create_dir_all(&folder).unwrap();
        let file = folder.join("agent.db");
        let db = Connection::open(&file).unwrap();
        db.execute_batch(
            "CREATE TABLE usage_history (id INTEGER PRIMARY KEY, recorded_at INTEGER NOT NULL,
                provider TEXT NOT NULL, account_key TEXT NOT NULL, email TEXT, account_id TEXT,
                limit_id TEXT NOT NULL, label TEXT NOT NULL, window_label TEXT, used_fraction REAL,
                status TEXT, resets_at INTEGER);
             INSERT INTO usage_history VALUES
                (1, 1000, 'anthropic', 'k', 'me@example.com', 'a', 'anthropic:5h', 'Claude 5 Hour', '5 Hour', 0.5, 'ok', 9000),
                (2, 2000, 'anthropic', 'k', 'me@example.com', 'a', 'anthropic:5h', 'Claude 5 Hour', '5 Hour', 0.03, 'ok', 9900),
                (3, 1500, 'deepseek', 'k', NULL, NULL, 'deepseek:balance', 'Balance', 'balance', 0.0, 'ok', NULL),
                (4, 2500, 'muse-code', 'k', NULL, NULL, '300m', '5 Hours', '5 Hours', 0.25, 'ok', 9500),
                -- A row of the credentials as a damaged file shows it among the readings.
                (5, 'anthropic', 'oauth', 'secret', NULL, NULL, 1700000000, 1700000001, NULL, NULL, NULL, NULL);",
        )
        .unwrap();
        drop(db);
        let dials = dials(&file).unwrap();
        assert_eq!(dials.len(), 3);
        assert_eq!(dials[0].label, "Claude 5 Hour");
        assert_eq!(dials[0].used, Some(0.03));
        assert_eq!(dials[0].read_at, time_of(2000));
        assert_eq!(dials[0].resets, Some(time_of(9900)));
        assert_eq!((dials[1].provider.as_str(), dials[1].resets), ("deepseek", None));
        // A limit named without its provider in front.
        assert_eq!(
            (dials[2].provider.as_str(), dials[2].limit.as_str(), dials[2].used),
            ("muse-code", "300m", Some(0.25))
        );
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn negative_or_non_finite_plan_prices_are_rejected() {
        let plans = Plans::parse(
            "anthropic plan NaN Bad\n\
             openai plan inf Bad\n\
             google plan -inf Bad\n\
             deepseek plan -10 Bad\n\
             xai plan $-5 Bad\n\
             free plan 0 Free Tier\n",
        );
        assert_eq!(plans.0.len(), 1);
        assert_eq!(
            plans.of("free"),
            Some(&Plan::Monthly {
                name: "Free Tier".into(),
                dollars: 0.0,
            })
        );
    }

    #[test]
    fn concurrent_first_load_writes_atomically_without_leaving_temp_files() {
        let folder = heron_core::test_tmp().join(format!("heron-plans-race-{}", heron_core::random_hex(12).unwrap()));
        let file = folder.join("plans");
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let file = file.clone();
                std::thread::spawn(move || Plans::load(&file).unwrap())
            })
            .collect();
        for handle in handles {
            let loaded = handle.join().unwrap();
            assert!(loaded.of("anthropic").is_some());
        }
        let entries: Vec<_> = fs::read_dir(&folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(entries, ["plans"]);
        fs::remove_dir_all(&folder).unwrap();
    }
}

//! A session's steps, read from its own file when the session is opened: the index keeps only
//! what search and sums need. The largest session here (73 MB) is read in well under a second.
//! A session still running is followed by reading only what was added (`read_more`).

use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Read, Seek, SeekFrom},
    ops::Range,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result};

use super::{
    Call, Event, Harness, Hit, Kind, MOST_FILE, MOST_LINE, Session, Step, Tool, WordKind, agents_in, argument_words,
    cut, describe, first_line, index, open_plain, time_of, whole_lines,
};

/// How long a step's summary may be, in characters.
const SUMMARY_CHARS: usize = 200;
/// How much of a tool's output a snippet looks in: what the index holds of it.
const OUTPUT_BYTES: usize = 2 * 1024;
/// How much of the text before and after a match a snippet shows.
const BEFORE_BYTES: usize = 60;
const AFTER_BYTES: usize = 140;

/// The steps of one session, in the order they happened.
pub struct Timeline {
    pub harness: Harness,
    pub source: PathBuf,
    pub steps: Vec<Step>,
    /// Where the next line starts.
    offset: u64,
    inode: u64,
    /// The time of the last line that had one.
    last: i64,
    /// Tool calls without a result yet: their step, by call id.
    calls: HashMap<String, usize>,
    /// When OMP saw each of those calls start.
    starts: HashMap<String, i64>,
    /// Claude Code: the step holding each request's usage.
    requests: HashMap<String, usize>,
}

impl Timeline {
    /// The timeline of the session kept in `source`.
    pub fn read(harness: Harness, source: &Path) -> Result<Timeline> {
        let mut timeline = Timeline::empty(harness, source.to_owned());
        timeline.read_more()?;
        Ok(timeline)
    }

    fn empty(harness: Harness, source: PathBuf) -> Timeline {
        Timeline {
            harness,
            source,
            steps: Vec::new(),
            offset: 0,
            inode: 0,
            last: 0,
            calls: HashMap::new(),
            starts: HashMap::new(),
            requests: HashMap::new(),
        }
    }

    /// Reads what was added to the file since the last read, up to its last whole line.
    /// A file that was replaced or shrank is read again from the start. Returns whether
    /// anything was read. Its name may come from another program, and the file may be put
    /// there by anyone who writes in its folder: only a plain file of a size a session has is
    /// read, line by line, as far as it went when it was opened.
    pub fn read_more(&mut self) -> Result<bool> {
        let (mut file, about) =
            open_plain(&self.source, MOST_FILE).with_context(|| format!("could not read {}", self.source.display()))?;
        let mut byte = [0];
        let kept = about.ino() == self.inode
            && about.len() >= self.offset
            && (self.offset == 0
                || (file.seek(SeekFrom::Start(self.offset - 1)).is_ok()
                    && file.read_exact(&mut byte).is_ok()
                    && byte[0] == b'\n'));
        if !kept {
            *self = Timeline::empty(self.harness, std::mem::take(&mut self.source));
            self.inode = about.ino();
        }
        let from = self.offset;
        file.seek(SeekFrom::Start(from))?;
        let next = whole_lines(file.take(about.len() - from), from, MOST_LINE, |line, at| {
            self.line(line, at);
            Ok(())
        })?;
        self.offset = next;
        Ok(next > from)
    }

    fn line(&mut self, line: &[u8], offset: u64) {
        let mut events = Vec::new();
        if let Some(at) = self.harness.events(line, &mut events).filter(|&at| at > 0) {
            self.last = at;
        }
        let at = self.last;
        let first = self.steps.len();
        let mut part = 0;
        for event in events {
            let made = match event {
                Event::Asked { by, text } => Some((Kind::Asked(by), first_line(&text, SUMMARY_CHARS))),
                Event::Thought(text) => Some((Kind::Thought, first_line(&text, SUMMARY_CHARS))),
                Event::Said(text) => Some((Kind::Said, first_line(&text, SUMMARY_CHARS))),
                Event::Call { id, name, arguments } => {
                    self.calls.insert(id.to_string(), self.steps.len());
                    let tool = Tool {
                        id: id.into_owned(),
                        agents: agents_in(&name, &arguments),
                        name: name.into_owned(),
                        ok: None,
                        took: None,
                        result: None,
                    };
                    Some((Kind::Tool(tool), describe(&arguments)))
                }
                Event::Started { id, at } => {
                    self.starts.insert(id, at);
                    None
                }
                Event::Result { id, ok, agents, .. } => {
                    let started = self.starts.remove(id.as_ref());
                    if let Some(index) = self.calls.remove(id.as_ref()) {
                        let step = &mut self.steps[index];
                        let called = super::ms_of(step.at).unwrap_or(at);
                        if let Kind::Tool(tool) = &mut step.kind {
                            tool.ok = Some(ok);
                            tool.result = Some(offset);
                            tool.took = Some(Duration::from_millis((at - started.unwrap_or(called)).max(0) as u64));
                            if !agents.is_empty() {
                                tool.agents = agents;
                            }
                        }
                    }
                    None
                }
                Event::Spend(spend) if spend.call == Call::Message => {
                    let usage = spend.usage();
                    let counted =
                        |usage: &super::Usage| usage.input + usage.output + usage.cache_read + usage.cache_write;
                    let held = spend
                        .request
                        .as_ref()
                        .and_then(|request| self.requests.get(request))
                        .copied();
                    match held {
                        // The same request again: its step keeps the most complete usage.
                        Some(index) => {
                            let held = &mut self.steps[index].usage;
                            if held.is_none_or(|held| counted(&held) < counted(&usage)) {
                                *held = Some(usage);
                            }
                        }
                        None if first < self.steps.len() => {
                            self.steps[first].usage = Some(usage);
                            if let Some(request) = spend.request {
                                self.requests.insert(request, first);
                            }
                        }
                        None => {}
                    }
                    None
                }
                Event::Model(model) => Some((Kind::Model(model.clone()), model)),
                Event::Compacted => Some((Kind::Compacted, String::new())),
                Event::Exit(ending) => {
                    let again = self
                        .steps
                        .last()
                        .is_some_and(|step| step.kind == Kind::Ended(ending.clone()));
                    (!again).then(|| (Kind::Ended(ending), String::new()))
                }
                Event::Failed(error) => Some((Kind::Failed(error.clone()), first_line(&error, SUMMARY_CHARS))),
                _ => None,
            };
            if let Some((kind, summary)) = made {
                self.steps.push(Step {
                    at: time_of(at),
                    kind,
                    summary,
                    offset,
                    part,
                    usage: None,
                });
                part += 1;
            }
        }
    }
}

/// The whole of a step, for when it is unfolded.
#[derive(Clone, PartialEq, Debug)]
pub struct Unfolded {
    /// What was asked, thought or said (Markdown), a tool call's arguments (JSON), or an error.
    pub text: String,
    /// A tool's output, whole.
    pub output: Option<String>,
}

/// Reads all of `step` from the session file `source`.
pub fn unfold(harness: Harness, source: &Path, step: &Step) -> Result<Unfolded> {
    let line = line_at(source, step.offset)?;
    let mut events = Vec::new();
    harness.events(&line, &mut events);
    let text = match events.into_iter().filter(Event::is_step).nth(step.part as usize) {
        Some(Event::Asked { text, .. } | Event::Thought(text) | Event::Said(text)) => text.into_owned(),
        Some(Event::Call { arguments, .. }) => serde_json::to_string_pretty(&arguments)?,
        Some(Event::Failed(text) | Event::Model(text)) => text,
        _ => String::new(),
    };
    let output = match &step.kind {
        Kind::Tool(Tool {
            id, result: Some(at), ..
        }) => {
            let line = line_at(source, *at)?;
            let mut events = Vec::new();
            harness.events(&line, &mut events);
            events.into_iter().find_map(|event| match event {
                Event::Result { id: of, output, .. } if of == id.as_str() => Some(output.join("\n")),
                _ => None,
            })
        }
        _ => None,
    };
    Ok(Unfolded { text, output })
}

/// Words around a search's match, with where the matched words are in them.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Snippet {
    pub text: String,
    /// Byte ranges of `text` that match a word of the search.
    pub marks: Vec<Range<usize>>,
}

/// The words around `hit` in its session, as `query` found them.
pub fn snippet(session: &Session, hit: &Hit, query: &str) -> Option<Snippet> {
    let terms = index::terms(query);
    let texts: Vec<String> = match hit.kind {
        WordKind::Title => session.title.iter().cloned().collect(),
        WordKind::Recap => session.recap.iter().cloned().collect(),
        kind => {
            let line = line_at(&session.source, hit.offset).ok()?;
            let mut events = Vec::new();
            session.harness.events(&line, &mut events);
            events
                .into_iter()
                .filter_map(|event| match (kind, event) {
                    (WordKind::Asked, Event::Asked { text, .. }) | (WordKind::Said, Event::Said(text)) => {
                        Some(text.into_owned())
                    }
                    (WordKind::Tool, Event::Call { arguments, .. }) => Some(argument_words(&arguments, OUTPUT_BYTES)),
                    (WordKind::Output | WordKind::Failed, Event::Result { output, .. }) => {
                        Some(cut(&output.join("\n"), OUTPUT_BYTES).to_owned())
                    }
                    (WordKind::Failed, Event::Failed(text)) => Some(text),
                    _ => None,
                })
                .collect()
        }
    };
    texts
        .iter()
        .find_map(|text| around(text, &terms))
        .or_else(|| texts.first().map(|text| around_start(text)))
}

/// The words around the first match of any of `terms` in `text`, letters compared without
/// their case.
fn around(text: &str, terms: &[String]) -> Option<Snippet> {
    let lower = text.to_ascii_lowercase();
    let terms: Vec<String> = terms.iter().map(|term| term.to_ascii_lowercase()).collect();
    let start = terms.iter().filter_map(|term| lower.find(term.as_str())).min()?;
    let mut from = start.saturating_sub(BEFORE_BYTES);
    while !text.is_char_boundary(from) {
        from -= 1;
    }
    let mut to = (start + AFTER_BYTES).min(text.len());
    while !text.is_char_boundary(to) {
        to += 1;
    }
    Some(snippet_of(text, &lower, from..to, &terms))
}

fn around_start(text: &str) -> Snippet {
    let shown = cut(text, BEFORE_BYTES + AFTER_BYTES);
    snippet_of(text, &text.to_ascii_lowercase(), 0..shown.len(), &[])
}

/// `text[range]` on one line, with "…" where it is cut, and the matches of `terms` marked.
fn snippet_of(text: &str, lower: &str, range: Range<usize>, terms: &[String]) -> Snippet {
    let lead = if range.start > 0 { "…" } else { "" };
    let mut shown = String::from(lead);
    // Line ends become spaces, which keeps every byte where it was.
    shown.extend(text[range.clone()].chars().map(|char| {
        if char.is_whitespace() && char.is_ascii() {
            ' '
        } else {
            char
        }
    }));
    let mut marks = Vec::new();
    let part = &lower[range.clone()];
    for term in terms.iter().filter(|term| !term.is_empty()) {
        let mut from = 0;
        while let Some(found) = part[from..].find(term.as_str()) {
            let start = from + found;
            marks.push(lead.len() + start..lead.len() + start + term.len());
            from = start + term.len();
        }
    }
    marks.sort_by_key(|mark| mark.start);
    if range.end < text.len() {
        shown.push('…');
    }
    Snippet { text: shown, marks }
}

/// The line that starts at `offset` in `path`, at most `MOST_LINE` bytes of it.
fn line_at(path: &Path, offset: u64) -> Result<Vec<u8>> {
    let (mut file, _) = open_plain(path, MOST_FILE).with_context(|| format!("could not read {}", path.display()))?;
    file.seek(SeekFrom::Start(offset))?;
    let mut line = Vec::new();
    BufReader::new(file.take(MOST_LINE as u64)).read_until(b'\n', &mut line)?;
    Ok(line)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::past::{
        Asker, Ending,
        fixtures::{self, Fixture},
    };

    fn kinds(timeline: &Timeline) -> Vec<String> {
        timeline
            .steps
            .iter()
            .map(|step| match &step.kind {
                Kind::Tool(tool) => format!("{} {}", tool.name, step.summary),
                kind => format!("{kind:?} {}", step.summary).trim().to_owned(),
            })
            .collect()
    }

    #[test]
    fn an_omp_session_is_its_steps_with_each_call_joined_to_its_result() {
        let fixture = Fixture::new();
        let mut timeline = Timeline::read(Harness::Omp, &fixture.omp_main).unwrap();
        assert_eq!(
            kinds(&timeline),
            [
                r#"Model("anthropic/claude-opus-5-5") anthropic/claude-opus-5-5"#,
                "Asked(You) Please measure the gpu dial",
                "Thought Let me look",
                "bash cargo test --workspace",
                "task 1 agent",
            ]
        );
        let steps = &timeline.steps;
        assert_eq!(steps[1].kind, Kind::Asked(Asker::You));
        assert_eq!(steps[2].usage.unwrap().cost, Some(0.5));
        assert_eq!((steps[3].offset, steps[3].part, steps[4].part), (steps[2].offset, 1, 2));
        let Kind::Tool(bash) = &steps[3].kind else { panic!() };
        // From its start to its result, not from the message.
        assert_eq!((bash.ok, bash.took), (Some(false), Some(Duration::from_secs(3))));
        let Kind::Tool(task) = &steps[4].kind else { panic!() };
        assert_eq!(
            (task.ok, task.took, task.agents.as_slice()),
            (Some(true), Some(Duration::from_secs(5)), &["Helper".to_owned()][..])
        );

        let unfolded = unfold(Harness::Omp, &fixture.omp_main, &steps[3]).unwrap();
        assert!(unfolded.text.contains("\"cargo test --workspace\""), "{unfolded:?}");
        assert_eq!(unfolded.output.as_deref(), Some("error: snapshot incus failed"));
        assert_eq!(
            unfold(Harness::Omp, &fixture.omp_main, &steps[2]).unwrap().text,
            "Let me look"
        );

        assert!(!timeline.read_more().unwrap());
        let more = fixtures::omp_main_more();
        fixtures::append(&fixture.omp_main, &format!("{}\n{}\n", more[0], more[1]));
        assert!(timeline.read_more().unwrap());
        assert_eq!(kinds(&timeline)[5..], ["Said All green now.", "Ended(Normally)"]);
        assert_eq!(timeline.steps[6].kind, Kind::Ended(Ending::Normally));

        // Replaced by a shorter file: read again from the start.
        fixtures::write(&fixture.omp_main, &fixtures::omp_main_lines()[..4]);
        assert!(timeline.read_more().unwrap());
        assert_eq!(timeline.steps.len(), 2);
        fs::remove_file(&fixture.omp_main).unwrap();
        assert!(timeline.read_more().is_err());
    }

    #[test]
    fn a_claude_code_request_shows_its_most_complete_usage_once() {
        let fixture = Fixture::new();
        let timeline = Timeline::read(Harness::Claude, &fixture.claude_main).unwrap();
        assert_eq!(
            kinds(&timeline),
            [
                "Asked(You) Make the snapshot work",
                "Thought hm",
                "Agent Look",
                "Said Sent a helper.",
                "Ended(Normally)"
            ]
        );
        let usage = timeline.steps[1].usage.unwrap();
        assert_eq!((usage.input, usage.output), (1_000_000, 1_000_000));
        assert!(timeline.steps[2..].iter().all(|step| step.usage.is_none()));
        let Kind::Tool(agent) = &timeline.steps[2].kind else {
            panic!()
        };
        assert_eq!(
            (agent.ok, agent.took, agent.agents.as_slice()),
            (Some(true), Some(Duration::from_secs(14)), &["Explore".to_owned()][..])
        );
        let unfolded = unfold(Harness::Claude, &fixture.claude_main, &timeline.steps[2]).unwrap();
        assert_eq!(unfolded.output.as_deref(), Some("Found it"));
    }

    #[test]
    fn a_snippet_is_cut_around_the_match_on_one_line() {
        let text = format!("{}needle in\nthe {}", "a".repeat(100), "b".repeat(200));
        let snippet = around(&text, &["NEEDLE".to_owned()]).unwrap();
        assert!(snippet.text.starts_with('…') && snippet.text.ends_with('…'));
        assert!(!snippet.text.contains('\n'));
        assert_eq!(&snippet.text[snippet.marks[0].clone()], "needle");
        assert_eq!(around("nothing here", &["needle".to_owned()]), None);
        assert_eq!(around_start("short").text, "short");
    }

    /// A session file replaced by a link or a pipe is not opened: the follower read a link to
    /// `/dev/zero` until the memory ran out, and waited on a pipe for good. One bigger than any
    /// session is not read either.
    #[test]
    fn a_session_file_that_is_a_link_a_pipe_or_too_big_is_not_read() {
        let fixture = Fixture::new();
        let step = Timeline::read(Harness::Omp, &fixture.omp_main).unwrap().steps[3].clone();
        let link = fixture.root.join("link.jsonl");
        std::os::unix::fs::symlink(&fixture.omp_main, &link).unwrap();
        assert!(Timeline::read(Harness::Omp, &link).is_err());
        assert!(unfold(Harness::Omp, &link, &step).is_err());
        let pipe = fixture.root.join("pipe.jsonl");
        fixtures::pipe(&pipe);
        let refused = fixtures::soon(move || {
            (
                Timeline::read(Harness::Omp, &pipe).is_err(),
                unfold(Harness::Omp, &pipe, &step).is_err(),
            )
        });
        assert_eq!(refused, (true, true));
        let big = fixture.root.join("big.jsonl");
        fixtures::write(&big, &fixtures::omp_main_lines());
        fs::File::options()
            .write(true)
            .open(&big)
            .unwrap()
            .set_len(MOST_FILE + 1)
            .unwrap();
        assert!(Timeline::read(Harness::Omp, &big).is_err());
    }
}

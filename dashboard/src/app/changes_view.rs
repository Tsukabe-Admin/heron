//! The Changes page: every file an agent changed, one file's diff at a time in Heron's look
//! (Look B: lighter navy with a thin mint left edge for added lines, deeper navy with a thin
//! pink left edge for taken-away lines, named by a legend), inline comments per line sent back
//! to the agent (or copied for a Tern agent), and Undo per file (asked first).

use std::collections::{HashMap, HashSet};

use iced::{
    Center, Element, Fill, Length, Padding, Task, clipboard,
    widget::{
        Column, Row, button, column, container, rich_text, row, scrollable, space,
        text::{Span as Piece, Wrapping},
        text_input,
    },
};

use super::{App, Message, Open, VIEW_PAD, WIDE, background, heading, link, press, show_in_tern, warned};
use crate::{
    changes::{self, Back, Comment, DEFAULT_CAP, Diff, FileSum, Hunk, Line, LineKind, PutBack, Since, Status, Summary},
    look::{self, ON_VIEW, ON_VIEW_SOFT, Press, fact, title, typed},
    model::Detail,
    view::{self, Changed, Seen, Want},
    worker::Order,
};

/// Comments, general note, and undone files currently in flight to an agent.
#[derive(Clone, Debug)]
pub struct Sending {
    pub comments: Vec<Comment>,
    pub general: String,
    pub undone: Vec<PutBack>,
}

/// State of the Changes page of one agent. It stays while the page is closed, so that what was
/// typed and put back is still there when it is opened again; it goes when another agent's
/// page is opened.
#[derive(Default)]
pub struct Page {
    /// The item id of the agent whose changes these are.
    pub item: Option<String>,
    /// The file shown: picked in the files list, or the first one shown, so that it stays when
    /// the list is read again in another order.
    pub open_file: Option<String>,
    /// Selected commit SHA when browsing one of the agent's commits (`Since::Commit`).
    pub open_commit: Option<String>,
    /// Per-commit `Summary` loaded asynchronously when a commit is picked, keyed by SHA.
    pub commit_summaries: HashMap<String, Result<Summary, String>>,
    /// Lock / generated files folded closed until clicked.
    pub unfolded_generated: HashSet<String>,
    /// Whether "Other changes in this folder since the last commit" (Tern agents) is open.
    pub show_others: bool,
    /// Line cap for the currently open file (starts at `DEFAULT_CAP`, doubles on "Show the other N lines").
    pub line_cap: usize,
    /// Collected line comments waiting to be sent.
    pub comments: Vec<Comment>,
    /// Inline comment currently being drafted: `(path, line, removed, quote, draft text)`.
    pub writing: Option<(String, u32, bool, String, String)>,
    /// "About all of it" general comment at the foot.
    pub general: String,
    /// Files undone in this review session (added as notes when sending comments).
    pub undone: Vec<PutBack>,
    /// Comments currently being sent in the background.
    pub sending: Option<Sending>,
    /// Pending Undo confirmation: file waiting for "Yes, undo it" / "No".
    pub undoing: Option<FileSum>,
    /// Outcome words shown at the top (e.g. "Sent.", "Copied.", undo result, error).
    pub note: Option<String>,
    /// On narrow screens (< WIDE), whether we are viewing the diff rather than the file list.
    pub narrow_diff: bool,
}

impl Page {
    /// Opens the page of the agent `item`: as it was left when it is the same agent's, empty
    /// otherwise. A question that waited on a yes, and the words of the last thing done, go.
    pub fn enter(&mut self, item: &str) {
        if self.item.as_deref() == Some(item) {
            self.undoing = None;
            self.note = None;
        } else {
            *self = Self {
                item: Some(item.to_owned()),
                line_cap: DEFAULT_CAP,
                ..Self::default()
            };
        }
    }

    /// The file shown of `summary`: the one picked, else the first not made by a program.
    pub fn shown<'a>(&self, summary: &'a Summary) -> Option<&'a FileSum> {
        self.open_file
            .as_deref()
            .and_then(|path| summary.files.iter().find(|f| f.path == path))
            .or_else(|| summary.files.iter().find(|f| !f.is_generated()))
            .or_else(|| summary.files.first())
    }

    pub fn pending_count(&self) -> usize {
        self.comments.len() + usize::from(!self.general.trim().is_empty()) + self.undone.len()
    }
}

/// Actions within the Changes page.
#[derive(Clone, Debug)]
pub enum Act {
    PickFile(String),
    PickCommit(Option<String>),
    /// Summary of a picked commit `(item, sha, result)` loaded in the background.
    CommitSummary(String, String, Result<Summary, String>),
    BackToList,
    ToggleOthers,
    ToggleGenerated(String),
    ShowMore,
    StartComment {
        path: String,
        line: u32,
        removed: bool,
        quote: String,
    },
    CommentText(String),
    AddComment,
    CancelComment,
    RemoveComment(usize),
    GeneralText(String),
    SendComments,
    /// Whether the comments reached the agent `item` (whose page sent them).
    CommentsSent(String, Result<String, String>),
    CopyComments,
    ShowInTern(u64),
    /// Whether Tern showed the agent's tab for `item`: only words, nothing typed is touched.
    Shown(String, Result<String, String>),
    AskUndo(FileSum),
    ConfirmUndo,
    CancelUndo,
    /// How putting back `path` (to `to`) on the page of `item` went.
    Undone {
        item: String,
        path: String,
        to: Back,
        result: Result<String, String>,
    },
}

impl App {
    /// The `Want::Changed` for `item` (if it is an agent with a folder), and the `Want::Diff`
    /// for whichever file is selected on the Changes page.
    pub(super) fn changes_wants(&self) -> Vec<Want> {
        let Some(Open::Changes(item_id)) = &self.open else {
            return Vec::new();
        };
        let Some(item) = self.find(item_id) else {
            return Vec::new();
        };
        let Detail::Agent {
            folder: Some(folder),
            session_file,
            worker,
            ..
        } = &item.detail
        else {
            return Vec::new();
        };
        let changed_want = Want::Changed {
            worker_id: worker.as_ref().map(|w| w.id.clone()),
            folder: folder.clone(),
            session_file: session_file.clone(),
        };
        let mut wants = vec![changed_want.clone()];
        if let Some(Seen::Changed(changed)) = self.seen.get(&changed_want) {
            let (active_since, active_summary) = match &self.changes_page.open_commit {
                Some(sha) => (
                    Since::Commit {
                        folder: changed.since.folder().to_path_buf(),
                        sha: sha.clone(),
                    },
                    self.changes_page
                        .commit_summaries
                        .get(sha)
                        .and_then(|res| res.as_ref().ok()),
                ),
                None => (changed.since.clone(), Some(&changed.summary)),
            };
            if let Some(file) = active_summary.and_then(|summary| self.changes_page.shown(summary)) {
                let cap = self.changes_page.line_cap.max(DEFAULT_CAP);
                wants.push(Want::Diff {
                    since: active_since,
                    path: file.path.clone(),
                    old_path: file.old_path.clone(),
                    limit: cap,
                });
            }
        }
        wants
    }

    /// What `item` changed, as last read, if it has been.
    pub(super) fn changed_of(&self, item: &crate::model::Item) -> Option<&Changed> {
        let Detail::Agent {
            folder: Some(folder),
            session_file,
            worker,
            ..
        } = &item.detail
        else {
            return None;
        };
        let want = Want::Changed {
            worker_id: worker.as_ref().map(|w| w.id.clone()),
            folder: folder.clone(),
            session_file: session_file.clone(),
        };
        match self.seen.get(&want) {
            Some(Seen::Changed(changed)) => Some(changed),
            _ => None,
        }
    }

    /// Keeps the file the open Changes page shows when what the agent changed is read again:
    /// in another order, or without the file shown (put back), which then gives way to the
    /// first.
    pub(super) fn pin_shown_file(&mut self) {
        let Some(Open::Changes(item_id)) = &self.open else {
            return;
        };
        let shown = self
            .find(item_id)
            .and_then(|item| self.changed_of(item))
            .and_then(|changed| match &self.changes_page.open_commit {
                Some(sha) => self
                    .changes_page
                    .commit_summaries
                    .get(sha)
                    .and_then(|res| res.as_ref().ok()),
                None => Some(&changed.summary),
            })
            .and_then(|summary| self.changes_page.shown(summary))
            .map(|file| file.path.clone());
        if shown.is_some() {
            self.changes_page.open_file = shown;
        }
    }

    pub(super) fn changes_act(&mut self, act: Act) -> Task<Message> {
        match act {
            Act::PickFile(path) => {
                self.changes_page.open_file = Some(path);
                self.changes_page.line_cap = DEFAULT_CAP;
                self.changes_page.undoing = None;
                self.changes_page.writing = None;
                self.changes_page.narrow_diff = true;
                Task::none()
            }
            Act::PickCommit(sha) => {
                self.changes_page.open_commit = sha.clone();
                self.changes_page.open_file = None;
                self.changes_page.line_cap = DEFAULT_CAP;
                self.changes_page.undoing = None;
                self.changes_page.writing = None;
                let Some(sha) = sha else {
                    return Task::none();
                };
                if matches!(self.changes_page.commit_summaries.get(&sha), Some(Ok(_))) {
                    return Task::none();
                }
                let Some(Open::Changes(item_id)) = &self.open else {
                    return Task::none();
                };
                let Some(folder) = self.find(item_id).and_then(|item| {
                    self.changed_of(item)
                        .map(|changed| changed.since.folder().to_path_buf())
                        .or_else(|| match &item.detail {
                            Detail::Agent { folder: Some(f), .. } => Some(std::path::PathBuf::from(f)),
                            _ => None,
                        })
                }) else {
                    return Task::none();
                };
                let (item, sha_req) = (item_id.clone(), sha.clone());
                Task::perform(
                    background(move || {
                        changes::summary(&Since::Commit { folder, sha: sha_req }, None, None)
                            .map_err(|error| format!("{error:#}"))
                    }),
                    move |result| Message::Changes(Act::CommitSummary(item, sha, result)),
                )
            }
            Act::CommitSummary(item, _, _) if self.changes_page.item.as_ref() != Some(&item) => Task::none(),
            Act::CommitSummary(_, sha, result) => {
                self.changes_page.commit_summaries.insert(sha, result);
                Task::none()
            }
            Act::BackToList => {
                self.changes_page.narrow_diff = false;
                Task::none()
            }
            Act::ToggleOthers => {
                self.changes_page.show_others = !self.changes_page.show_others;
                Task::none()
            }
            Act::ToggleGenerated(path) => {
                if !self.changes_page.unfolded_generated.remove(&path) {
                    self.changes_page.unfolded_generated.insert(path.clone());
                }
                self.changes_page.open_file = Some(path);
                self.changes_page.narrow_diff = true;
                Task::none()
            }
            Act::ShowMore => {
                self.changes_page.line_cap = self.changes_page.line_cap.max(DEFAULT_CAP) + 800;
                Task::none()
            }
            Act::StartComment {
                path,
                line,
                removed,
                quote,
            } => {
                self.changes_page.writing = Some((path, line, removed, quote, String::new()));
                Task::none()
            }
            Act::CommentText(text) => {
                if let Some(draft) = &mut self.changes_page.writing {
                    draft.4 = text;
                }
                Task::none()
            }
            Act::AddComment => {
                if let Some((path, line, removed, quote, note)) = self.changes_page.writing.take()
                    && !note.trim().is_empty()
                {
                    self.changes_page.comments.push(Comment {
                        path,
                        line,
                        removed,
                        quote,
                        note,
                    });
                }
                Task::none()
            }
            Act::CancelComment => {
                self.changes_page.writing = None;
                Task::none()
            }
            Act::RemoveComment(index) => {
                if index < self.changes_page.comments.len() {
                    self.changes_page.comments.remove(index);
                }
                Task::none()
            }
            Act::GeneralText(text) => {
                self.changes_page.general = text;
                Task::none()
            }
            Act::SendComments => {
                if self.changes_page.sending.is_some() {
                    return Task::none();
                }
                let text = changes::comments_text(
                    &self.changes_page.comments,
                    &self.changes_page.general,
                    &self.changes_page.undone,
                );
                if text.is_empty() {
                    return Task::none();
                }
                let Some(Open::Changes(item_id)) = &self.open else {
                    return Task::none();
                };
                let worker_id = self.find(item_id).and_then(|item| match &item.detail {
                    Detail::Agent { worker: Some(w), .. } => Some(w.id.clone()),
                    _ => None,
                });
                let Some(worker_id) = worker_id else {
                    return Task::none();
                };
                self.changes_page.sending = Some(Sending {
                    comments: std::mem::take(&mut self.changes_page.comments),
                    general: std::mem::take(&mut self.changes_page.general),
                    undone: std::mem::take(&mut self.changes_page.undone),
                });
                let (item, keeper) = (item_id.clone(), self.keeper);
                self.changes_page.note = Some("Sending comments…".to_owned());
                Task::perform(
                    background(move || {
                        keeper(&worker_id, &Order::Say { text })
                            .map(|()| "Sent.".to_owned())
                            .map_err(|error| format!("Could not send comments: {error:#}"))
                    }),
                    move |result| Message::Changes(Act::CommentsSent(item, result)),
                )
            }
            // Only on the page that sent them: another agent's page holds its own.
            Act::CommentsSent(item, _) if self.changes_page.item.as_ref() != Some(&item) => Task::none(),
            Act::CommentsSent(_, result) => {
                let in_flight = self.changes_page.sending.take();
                match result {
                    Ok(words) => {
                        // Preserve any new comments, general edits, or undos made while sending.
                        self.changes_page.note = Some(words);
                    }
                    Err(problem) => {
                        // Restore/merge the failed snapshot back without overwriting new edits.
                        if let Some(prev) = in_flight {
                            let mut merged = prev.comments;
                            merged.append(&mut self.changes_page.comments);
                            self.changes_page.comments = merged;
                            if !prev.general.trim().is_empty() {
                                if self.changes_page.general.trim().is_empty() {
                                    self.changes_page.general = prev.general;
                                } else {
                                    self.changes_page.general =
                                        format!("{}\n{}", prev.general, self.changes_page.general);
                                }
                            }
                            let mut merged_undone = prev.undone;
                            for put in std::mem::take(&mut self.changes_page.undone) {
                                if !merged_undone.iter().any(|u| u.path == put.path) {
                                    merged_undone.push(put);
                                }
                            }
                            self.changes_page.undone = merged_undone;
                        }
                        self.changes_page.note = Some(problem);
                    }
                }
                Task::none()
            }
            Act::CopyComments => {
                let text = changes::comments_text(
                    &self.changes_page.comments,
                    &self.changes_page.general,
                    &self.changes_page.undone,
                );
                if text.is_empty() {
                    return Task::none();
                }
                self.changes_page.note = Some("Copied the comments to the clipboard.".to_owned());
                clipboard::write(text)
            }
            Act::ShowInTern(pane) => {
                let Some(item) = self.changes_page.item.clone() else {
                    return Task::none();
                };
                Task::perform(background(move || show_in_tern(pane)), move |result| {
                    Message::Changes(Act::Shown(item, result))
                })
            }
            Act::Shown(item, _) if self.changes_page.item.as_ref() != Some(&item) => Task::none(),
            Act::Shown(_, result) => {
                self.changes_page.note = Some(result.map_or_else(|problem| problem, |_| "Shown in Tern.".to_owned()));
                Task::none()
            }
            Act::AskUndo(file) => {
                self.changes_page.undoing = Some(file);
                Task::none()
            }
            Act::CancelUndo => {
                self.changes_page.undoing = None;
                Task::none()
            }
            Act::ConfirmUndo => {
                let Some(file) = self.changes_page.undoing.take() else {
                    return Task::none();
                };
                let Some(Open::Changes(item_id)) = &self.open else {
                    return Task::none();
                };
                let Some(changed) = self.find(item_id).and_then(|item| self.changed_of(item)) else {
                    return Task::none();
                };
                let (since, to) = (changed.since.clone(), changed.back());
                let (item, path, undoer) = (item_id.clone(), file.path.clone(), self.undoer);
                let copied = changed.copy.as_ref().map_or_else(Vec::new, |copy| copy.copied.clone());
                self.changes_page.note = Some(format!("Putting back {path}…"));
                Task::perform(
                    background(move || {
                        changes::came_with_the_copy(&copied, &file)
                            .and_then(|()| undoer(&since, &file))
                            .map_err(|error| format!("{error:#}"))
                    }),
                    move |result| Message::Changes(Act::Undone { item, path, to, result }),
                )
            }
            Act::Undone { item, .. } if self.changes_page.item.as_ref() != Some(&item) => Task::none(),
            Act::Undone { path, to, result, .. } => {
                match result {
                    Ok(words) => {
                        if !self.changes_page.undone.iter().any(|put| put.path == path) {
                            self.changes_page.undone.push(PutBack { path, to });
                        }
                        self.changes_page.note = Some(words);
                        // What it changed is read again at once, so the file leaves the list.
                        view::look_at_changes_again();
                    }
                    Err(problem) => {
                        self.changes_page.note = Some(problem);
                    }
                }
                Task::none()
            }
        }
    }

    /// Full-window Changes view for `item_id`.
    pub(super) fn changes_view<'a>(&'a self, item_id: &'a str, width: f32) -> Element<'a, Message> {
        let item = self.find(item_id);
        let name = item.map_or("Agent", |item| item.name.as_str());
        let (worker, pane) = item
            .and_then(|item| match &item.detail {
                Detail::Agent { worker, pane, .. } => Some((worker.as_ref(), *pane)),
                _ => None,
            })
            .unwrap_or((None, None));
        let changed = item.and_then(|item| self.changed_of(item));

        let pending = self.changes_page.pending_count();
        let mut header_actions = Row::new().spacing(look::S8).align_y(Center);
        if pending > 0 {
            if worker.is_some() {
                if self.changes_page.sending.is_none() {
                    let label = match pending {
                        1 => "Send 1 comment".to_owned(),
                        n => format!("Send {n} comments"),
                    };
                    header_actions = header_actions.push(press(label, Press::Go, Message::Changes(Act::SendComments)));
                }
            } else {
                header_actions = header_actions.push(press(
                    "Copy the comments",
                    Press::Go,
                    Message::Changes(Act::CopyComments),
                ));
                if let Some(pane) = pane {
                    header_actions = header_actions.push(press(
                        "Show in Tern",
                        Press::Plain,
                        Message::Changes(Act::ShowInTern(pane)),
                    ));
                }
            }
        }
        header_actions = header_actions.push(press(
            "Close",
            Press::Plain,
            Message::Open(Open::Thing(item_id.to_owned())),
        ));

        let commit_state = self
            .changes_page
            .open_commit
            .as_deref()
            .map(|sha| (sha, self.changes_page.commit_summaries.get(sha)));
        let subtitle = match (changed, commit_state) {
            (Some(_), Some((sha, Some(Ok(cs))))) => {
                let (add, rem) = cs.totals();
                let short = sha.get(..7).unwrap_or(sha);
                format!("Commit {short}. {} files, +{add} −{rem}.", cs.files.len())
            }
            (Some(_), Some((sha, Some(Err(_))))) => {
                format!("Commit {}.", sha.get(..7).unwrap_or(sha))
            }
            (Some(_), Some((sha, None))) => {
                format!("Commit {}. Reading…", sha.get(..7).unwrap_or(sha))
            }
            (Some(changed), None) => {
                let (add, rem) = changed.summary.totals();
                let origin = match (&changed.copy, &changed.since, changed.back()) {
                    (Some(copy), _, Back::Merged) => {
                        format!(
                            "Since your branch was last merged into its own copy of {}.",
                            copy.project_name()
                        )
                    }
                    (Some(copy), ..) => format!("Since it started, in its own copy of {}.", copy.project_name()),
                    (None, Since::Start { .. }, _) => "Since it started.".to_owned(),
                    (None, Since::LastCommit { .. }, _) => "Since the last commit in this folder.".to_owned(),
                    (None, Since::Commit { sha, .. }, _) => format!("Commit {}.", sha.get(..7).unwrap_or(sha)),
                };
                format!("{origin} {} files, +{add} −{rem}.", changed.summary.files.len())
            }
            (None, _) => "Reading what changed…".to_owned(),
        };

        // Legend for Look B: mint = added, pink = taken away.
        let legend = row![
            look::chip(look::MINT),
            fact("added", ON_VIEW_SOFT),
            space().width(look::S12),
            look::chip(look::PINK),
            fact("taken away", ON_VIEW_SOFT),
        ]
        .spacing(look::S4)
        .align_y(Center);

        let top = row![
            column![
                title(format!("Changes of \"{name}\""), ON_VIEW).wrapping(Wrapping::WordOrGlyph),
                row![fact(subtitle, ON_VIEW_SOFT), space().width(look::S16), legend].align_y(Center),
            ]
            .spacing(look::S4)
            .width(Fill),
            header_actions,
        ]
        .spacing(look::S16)
        .align_y(Center);

        let mut page = column![top].spacing(look::S16);
        if let Some(note) = &self.changes_page.note {
            page = page.push(fact(note.as_str(), ON_VIEW).wrapping(Wrapping::Word));
        }

        let Some(changed) = changed else {
            return container(page.padding(VIEW_PAD))
                .width(Fill)
                .height(Fill)
                .style(look::view)
                .into();
        };
        let summary = &changed.summary;
        if let Some(problem) = &changed.problem {
            page = page.push(warned(problem.clone()));
        }

        if !summary.escaped.is_empty() {
            page = page.push(warned(format!(
                "It also changed {} file(s) in your own folder: {}",
                summary.escaped.len(),
                summary.escaped.join(", ")
            )));
        }

        if summary.files.is_empty() && !summary.plain_names.is_empty() {
            let names: Vec<Element<'a, Message>> = summary
                .plain_names
                .iter()
                .map(|p| typed(p.as_str(), ON_VIEW).into())
                .collect();
            page = page
                .push(fact(
                    "Not a git project: only the names of the files it changed are known.",
                    ON_VIEW_SOFT,
                ))
                .push(Column::with_children(names).spacing(look::S4));
            return container(page.padding(VIEW_PAD))
                .width(Fill)
                .height(Fill)
                .style(look::view)
                .into();
        }

        if summary.files.is_empty() && summary.commits.is_empty() {
            if changed.problem.is_none() {
                page = page.push(fact("No files changed yet.", ON_VIEW_SOFT));
            }
            return container(page.padding(VIEW_PAD))
                .width(Fill)
                .height(Fill)
                .style(look::view)
                .into();
        }

        let (active_files, active_summary, commit_status): (&[FileSum], Option<&Summary>, Option<Result<&str, &str>>) =
            match commit_state {
                Some((_, Some(Ok(cs)))) => (&cs.files[..], Some(cs), None),
                Some((_, Some(Err(err)))) => (&[], None, Some(Err(err.as_str()))),
                Some((_, None)) => (&[], None, Some(Ok("Reading the commit…"))),
                None => (&summary.files[..], Some(summary), None),
            };

        let selected = active_summary.and_then(|s| self.changes_page.shown(s));
        let wide = width >= WIDE;
        let files_pane = self.changes_files_pane(
            active_files,
            active_summary,
            &summary.commits,
            selected.map(|f| f.path.as_str()),
        );
        let diff_pane = match commit_status {
            Some(Ok(msg)) => container(fact(msg, ON_VIEW_SOFT)).into(),
            Some(Err(err)) => container(warned(err.to_owned())).into(),
            None => self.changes_diff_pane(changed, selected, !wide),
        };

        let body: Element<'a, Message> = if wide {
            row![
                container(files_pane).width(Length::FillPortion(30)).height(Fill),
                container(diff_pane).width(Length::FillPortion(70)).height(Fill),
            ]
            .spacing(look::S20)
            .height(Fill)
            .into()
        } else if self.changes_page.narrow_diff {
            diff_pane
        } else {
            files_pane
        };

        let content = page.push(body).height(Fill);
        container(content.padding(VIEW_PAD))
            .width(Fill)
            .height(Fill)
            .style(look::view)
            .into()
    }

    fn changes_files_pane<'a>(
        &'a self,
        files: &'a [FileSum],
        read: Option<&'a Summary>,
        commits: &'a [crate::changes::AgentCommit],
        selected: Option<&str>,
    ) -> Element<'a, Message> {
        let mut list = Column::new().spacing(look::S4);
        let (own, other): (Vec<&FileSum>, Vec<&FileSum>) = files.iter().partition(|f| f.its_own);
        let row = |file: &'a FileSum| {
            let marked =
                |names: fn(&Summary) -> &Vec<String>| read.is_some_and(|read| names(read).contains(&file.path));
            self.file_row(
                file,
                selected == Some(file.path.as_str()),
                marked(|read| &read.in_the_way),
                marked(|read| &read.submodules),
            )
        };
        for file in own {
            list = list.push(row(file));
        }
        if !other.is_empty() {
            let toggle = link(
                match self.changes_page.show_others {
                    true => format!("Hide {} other changes in this folder", other.len()),
                    false => format!("Other changes in this folder ({})", other.len()),
                },
                Message::Changes(Act::ToggleOthers),
            );
            list = list.push(space().height(look::S8)).push(toggle);
            if self.changes_page.show_others {
                for file in other {
                    list = list.push(row(file));
                }
            }
        }
        if !commits.is_empty() {
            list = list.push(heading("Its commits"));
            if self.changes_page.open_commit.is_some() {
                list = list.push(link("All changes together", Message::Changes(Act::PickCommit(None))));
            }
            for commit in commits {
                let short = commit.sha.get(..7).unwrap_or(&commit.sha);
                let label = format!("{short}  {} file(s)", commit.files);
                list = list.push(link(label, Message::Changes(Act::PickCommit(Some(commit.sha.clone())))));
            }
        }
        scrollable(list.padding(Padding::ZERO.right(look::S8)))
            .direction(look::scrollbar_over())
            .height(Fill)
            .style(look::scroll(ON_VIEW_SOFT))
            .into()
    }

    /// One file in the list. `in_the_way` when it is new in an agent's copy and a file of the
    /// same name in the user's own folder, one git does not keep there, stops bringing it in;
    /// `own_project` when it is a git project of its own in the copy (a submodule), whose
    /// commits stay with the copy.
    fn file_row<'a>(
        &'a self,
        file: &'a FileSum,
        active: bool,
        in_the_way: bool,
        own_project: bool,
    ) -> Element<'a, Message> {
        let status_word = match file.status {
            Status::Added => " new",
            Status::Deleted => " deleted",
            Status::Renamed => " renamed",
            Status::Changed => "",
        };
        let counts = match (file.added, file.removed) {
            (Some(a), Some(r)) => format!("+{a} −{r}"),
            _ => "binary".to_owned(),
        };
        let generated = file.is_generated() && !self.changes_page.unfolded_generated.contains(&file.path);
        let name = file.path.rsplit('/').next().unwrap_or(&file.path);
        let dir = file.path.strip_suffix(name).unwrap_or("").trim_end_matches('/');
        let mut col = column![
            row![
                typed(format!("{name}{status_word}"), ON_VIEW).width(Fill),
                typed(counts, ON_VIEW_SOFT),
            ]
            .spacing(look::S8)
        ];
        if !dir.is_empty() {
            col = col.push(fact(look::cut_start(dir, 34), ON_VIEW_SOFT));
        }
        if in_the_way {
            col = col.push(fact("your own untracked one stops Bring in", ON_VIEW_SOFT));
        }
        if own_project {
            col = col.push(fact(
                "a git project of its own: commits made inside it go with the copy",
                ON_VIEW_SOFT,
            ));
        }
        if generated {
            col = col.push(fact("made by a program (click to open)", ON_VIEW_SOFT));
        }
        let message = if generated {
            Message::Changes(Act::ToggleGenerated(file.path.clone()))
        } else {
            Message::Changes(Act::PickFile(file.path.clone()))
        };
        button(col)
            .width(Fill)
            .padding([look::S8, look::S12])
            .style(move |theme, status| match active {
                true => look::hollow_active(look::Square::Open)(theme, status),
                false => look::hollow_entry(look::Square::Open)(theme, status),
            })
            .on_press(message)
            .into()
    }

    fn changes_diff_pane<'a>(
        &'a self,
        changed: &'a Changed,
        selected: Option<&'a FileSum>,
        narrow: bool,
    ) -> Element<'a, Message> {
        let mut col = Column::new().spacing(look::S12);
        if narrow {
            col = col.push(link("← Files", Message::Changes(Act::BackToList)));
        }
        let Some(file) = selected else {
            return col.push(fact("Pick a file to see what changed.", ON_VIEW_SOFT)).into();
        };

        let since = &changed.since;
        let active_since = match &self.changes_page.open_commit {
            Some(sha) => Since::Commit {
                folder: since.folder().to_path_buf(),
                sha: sha.clone(),
            },
            None => since.clone(),
        };
        let cap = self.changes_page.line_cap.max(DEFAULT_CAP);
        let want = Want::Diff {
            since: active_since.clone(),
            path: file.path.clone(),
            old_path: file.old_path.clone(),
            limit: cap,
        };

        let mut head = row![typed(&file.path, ON_VIEW).wrapping(Wrapping::WordOrGlyph).width(Fill),]
            .spacing(look::S12)
            .align_y(Center);
        // Since the last commit, a new file may be yours as well as the agent's: Undo, which
        // would delete it, refuses it.
        let not_undone =
            matches!(active_since, Since::LastCommit { .. }) && matches!(file.status, Status::Added | Status::Renamed);
        if !matches!(active_since, Since::Commit { .. }) && !not_undone {
            head = head.push(press(
                "Undo this file",
                Press::Plain,
                Message::Changes(Act::AskUndo(file.clone())),
            ));
        }
        col = col.push(head);
        if not_undone {
            col = col.push(
                fact(
                    "Heron does not undo this file: it is not in the last commit, and Heron cannot tell whether you or the agent made it.",
                    ON_VIEW_SOFT,
                )
                .wrapping(Wrapping::Word),
            );
        }

        // Ask-first confirmation for Undo, in words of what it really puts back.
        if let Some(undoing) = &self.changes_page.undoing
            && undoing.path == file.path
        {
            let path = &file.path;
            let question = match changed.back() {
                Back::Start => {
                    format!("Put back {path} as it was before it started? What it changed in this file is lost.")
                }
                Back::Merged => format!(
                    "Put back {path} as it is on your branch, as last merged into its copy? What it changed in this file is lost."
                ),
                Back::LastCommit => format!(
                    "Put back {path} as it was at the last commit? Every change made to it since is lost: the agent's, and your own uncommitted edits to it too."
                ),
            };
            col = col.push(look::sunk(
                column![
                    fact(question, ON_VIEW).wrapping(Wrapping::Word),
                    row![
                        press("Yes, undo it", Press::Plain, Message::Changes(Act::ConfirmUndo)),
                        press("No", Press::Plain, Message::Changes(Act::CancelUndo)),
                    ]
                    .spacing(look::S8),
                ]
                .spacing(look::S8),
                look::Square::Open,
            ));
        }

        if file.is_generated() && !self.changes_page.unfolded_generated.contains(&file.path) {
            col = col.push(fact(
                "Made by a program (lock file): folded to keep the window fast.",
                ON_VIEW_SOFT,
            ));
        } else {
            match self.seen.get(&want) {
                Some(Seen::Diff(diff)) => {
                    col = col.push(self.render_diff(diff));
                }
                Some(Seen::Nothing(why)) => {
                    col = col.push(fact(why.as_str(), ON_VIEW_SOFT).wrapping(Wrapping::Word));
                }
                _ => {
                    col = col.push(fact("Reading the diff…", ON_VIEW_SOFT));
                }
            }
        }

        // General comment input at the foot of the diff pane.
        let general = text_input("About all of it…", &self.changes_page.general)
            .on_input(|t| Message::Changes(Act::GeneralText(t)))
            .padding(look::FIELD_PAD)
            .style(look::field);
        col = col.push(heading("About all of it")).push(general);

        scrollable(col.padding(Padding::ZERO.right(look::S8)))
            .direction(look::scrollbar_over())
            .height(Fill)
            .style(look::scroll(ON_VIEW_SOFT))
            .into()
    }

    fn render_diff<'a>(&'a self, diff: &'a Diff) -> Element<'a, Message> {
        if diff.binary {
            return fact("A binary file: its contents are not shown.", ON_VIEW_SOFT).into();
        }
        if diff.hunks.is_empty() {
            return fact("No line changes in this file.", ON_VIEW_SOFT).into();
        }
        let mut out = Column::new().spacing(look::S12);
        let mut prev_new_end: Option<u32> = None;
        for hunk in &diff.hunks {
            if let Some(prev) = prev_new_end
                && hunk.new_start > prev
            {
                let gap = hunk.new_start - prev;
                out = out.push(fact(format!("{gap} lines not changed"), ON_VIEW_SOFT));
            }
            out = out.push(self.render_hunk(&diff.path, hunk));
            prev_new_end = Some(hunk.new_start + hunk.new_count);
        }
        if let Some(left) = diff.cut {
            out = out.push(link(
                format!("Show the other {left} lines"),
                Message::Changes(Act::ShowMore),
            ));
        }
        out.into()
    }

    fn render_hunk<'a>(&'a self, path: &'a str, hunk: &'a Hunk) -> Element<'a, Message> {
        let end = hunk.new_start + hunk.new_count.saturating_sub(1);
        let header = fact(format!("Lines {}–{end}", hunk.new_start), ON_VIEW_SOFT);
        let mut rows = Column::new();
        for line in &hunk.lines {
            rows = rows.push(self.render_line(path, line));
            // Show any inline comment editor attached to this line.
            if let Some((w_path, w_line, w_rem, _, text)) = &self.changes_page.writing
                && w_path == path
                && ((line.kind == LineKind::Removed && *w_rem && line.old == Some(*w_line))
                    || (line.kind != LineKind::Removed && !*w_rem && line.new == Some(*w_line)))
            {
                rows = rows.push(
                    container(
                        column![
                            text_input("Your comment on this line…", text)
                                .on_input(|t| Message::Changes(Act::CommentText(t)))
                                .on_submit(Message::Changes(Act::AddComment))
                                .padding(look::FIELD_PAD)
                                .style(look::field),
                            row![
                                press("Add", Press::Plain, Message::Changes(Act::AddComment)),
                                link("Cancel", Message::Changes(Act::CancelComment)),
                            ]
                            .spacing(look::S12)
                            .align_y(Center),
                        ]
                        .spacing(look::S8),
                    )
                    .padding([look::S8, look::S12])
                    .width(Fill),
                );
            }
            // Show saved comments attached to this line.
            for (idx, comment) in self.changes_page.comments.iter().enumerate() {
                let matches = comment.path == path
                    && ((line.kind == LineKind::Removed && comment.removed && line.old == Some(comment.line))
                        || (line.kind != LineKind::Removed && !comment.removed && line.new == Some(comment.line)));
                if matches {
                    rows = rows.push(
                        container(look::sunk(
                            row![
                                fact(comment.note.as_str(), ON_VIEW)
                                    .wrapping(Wrapping::Word)
                                    .width(Fill),
                                link("remove", Message::Changes(Act::RemoveComment(idx))),
                            ]
                            .spacing(look::S12)
                            .align_y(Center),
                            look::Square::Open,
                        ))
                        .padding([look::S4, look::S12])
                        .width(Fill),
                    );
                }
            }
        }
        column![header, look::code_box(rows)].spacing(look::S4).into()
    }

    fn render_line<'a>(&'a self, path: &'a str, line: &'a Line) -> Element<'a, Message> {
        let sign = match line.kind {
            LineKind::Added => "+",
            LineKind::Removed => "−",
            LineKind::Same => " ",
            LineKind::NoNewline => "\\",
        };
        let ink = match line.kind {
            LineKind::Added => ON_VIEW,
            LineKind::Removed | LineKind::Same | LineKind::NoNewline => ON_VIEW_SOFT,
        };
        let num_str = match (line.old, line.new) {
            (Some(o), Some(n)) => format!("{o:>4} {n:>4}"),
            (Some(o), None) => format!("{o:>4}     "),
            (None, Some(n)) => format!("     {n:>4}"),
            (None, None) => "         ".to_owned(),
        };
        let target_line = match line.kind {
            LineKind::Removed => line.old.map(|n| (n, true)),
            _ => line.new.map(|n| (n, false)),
        };
        let gutter: Element<'a, Message> = match target_line {
            Some((num, removed)) => button(typed(num_str, ON_VIEW_SOFT))
                .padding([0, 4])
                .style(look::gauge)
                .on_press(Message::Changes(Act::StartComment {
                    path: path.to_owned(),
                    line: num,
                    removed,
                    quote: line.text.clone(),
                }))
                .into(),
            None => container(typed(num_str, ON_VIEW_SOFT)).padding([0, 4]).into(),
        };

        let code_body: Element<'a, Message> = if line.marks.is_empty() {
            typed(format!("{sign} {}", line.text), ink)
                .wrapping(Wrapping::None)
                .into()
        } else {
            let mut spans: Vec<Piece<'_, ()>> = vec![Piece::new(format!("{sign} ")).color(ink).font(look::MONO)];
            let mut cursor = 0;
            for range in &line.marks {
                if range.start > cursor && range.start <= line.text.len() {
                    spans.push(Piece::new(&line.text[cursor..range.start]).color(ink).font(look::MONO));
                }
                if range.end <= line.text.len() && range.start < range.end {
                    let mut span = Piece::new(&line.text[range.start..range.end])
                        .color(ink)
                        .font(look::MONO);
                    match line.kind {
                        LineKind::Added => span = span.background(look::RISE),
                        LineKind::Removed => span = span.underline(true),
                        _ => {}
                    }
                    spans.push(span);
                }
                cursor = range.end;
            }
            if cursor < line.text.len() {
                spans.push(Piece::new(&line.text[cursor..]).color(ink).font(look::MONO));
            }
            rich_text(spans).size(look::SMALL).wrapping(Wrapping::None).into()
        };

        // Thin 3 px mint/pink left edge for Look B!
        let edge = container(space().width(3).height(20)).style(look::diff_edge(line.kind));
        container(
            row![edge, gutter, container(code_body).clip(true).width(Fill)]
                .spacing(look::S4)
                .align_y(Center),
        )
        .width(Fill)
        .style(look::diff_line(line.kind))
        .into()
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::{Path, PathBuf},
        process::Command,
        sync::Mutex,
    };

    use super::*;
    use crate::{
        app::tests::{clicks, feed, outputs, shows},
        changes::AgentCommit,
        look::Mode,
        lookout::Update,
        model::{Isolation, Item, Kind, Sight, Source, Uses, Worker},
    };

    struct TempRepo(PathBuf);

    impl TempRepo {
        fn new() -> Self {
            let dir = heron_core::test_tmp().join(format!("heron-cv-{}", heron_core::random_hex(12).unwrap()));
            fs::create_dir_all(&dir).unwrap();
            let run = |args: &[&str]| {
                let out = Command::new("git").args(args).current_dir(&dir).output().unwrap();
                assert!(
                    out.status.success(),
                    "git {:?} failed: {}",
                    args,
                    String::from_utf8_lossy(&out.stderr)
                );
            };
            run(&["init", "-q"]);
            run(&["config", "user.email", "test@example.com"]);
            run(&["config", "user.name", "Test"]);
            Self(dir)
        }

        fn commit_file(&self, name: &str, contents: &str, msg: &str) -> String {
            fs::write(self.0.join(name), contents).unwrap();
            let run = |args: &[&str]| {
                let out = Command::new("git").args(args).current_dir(&self.0).output().unwrap();
                assert!(
                    out.status.success(),
                    "git {:?} failed: {}",
                    args,
                    String::from_utf8_lossy(&out.stderr)
                );
                String::from_utf8_lossy(&out.stdout).trim().to_owned()
            };
            run(&["add", name]);
            run(&["commit", "-q", "-m", msg]);
            run(&["rev-parse", "HEAD"])
        }
    }

    impl Drop for TempRepo {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn worker_item(id: &str, folder: &Path) -> Item {
        Item {
            id: format!("worker:{id}"),
            source: Source::Process,
            kind: Kind::Agent,
            isolation: Isolation::Process,
            name: "Commit agent".to_owned(),
            running: true,
            started_by: "Heron".to_owned(),
            owner: None,
            uses: Uses::default(),
            now: "waiting for you".to_owned(),
            active: false,
            since: Some(100),
            detail: Detail::Agent {
                state_file: None,
                harness: "omp".to_owned(),
                pid: 42,
                folder: Some(folder.display().to_string()),
                pane: None,
                session_file: None,
                last_deed: None,
                helpers: Vec::new(),
                asks: Vec::new(),
                worker: Some(Worker {
                    id: id.to_owned(),
                    model: None,
                    task: "Commit work".to_owned(),
                    said: None,
                    ended: None,
                }),
            },
            ending: None,
        }
    }

    #[test]
    fn clean_working_tree_with_commits_shows_commits_and_loads_commit_files() {
        let repo = TempRepo::new();
        let _base = repo.commit_file("base.txt", "base\n", "init");
        let sha = repo.commit_file("commit_only.txt", "added in commit\n", "add commit_only");
        let short = &sha[..7];

        let agent = worker_item("c1", &repo.0);
        let mut app = App::new(Some(Open::Thing(agent.id.clone())), Mode::LightGrey);
        let _ = app.update(Message::Watch(Update::Sight(Sight {
            items: vec![agent.clone()],
            ..Sight::default()
        })));
        let want = Want::Changed {
            worker_id: Some("c1".to_owned()),
            folder: repo.0.display().to_string(),
            session_file: None,
        };
        let make_changed = || {
            Seen::Changed(Box::new(Changed {
                since: Since::LastCommit { folder: repo.0.clone() },
                copy: None,
                summary: Summary {
                    files: Vec::new(),
                    commits: vec![AgentCommit {
                        sha: sha.clone(),
                        files: 1,
                    }],
                    ..Summary::default()
                },
                problem: None,
            }))
        };
        let _ = app.update(Message::View((want.clone(), make_changed())));
        assert!(shows(&app, "1 commit(s) made"));
        assert!(shows(&app, "See the changes"));

        let _ = app.update(Message::Open(Open::Changes(agent.id.clone())));
        let _ = app.update(Message::View((want, make_changed())));
        assert!(!shows(&app, "No files changed yet."));
        assert!(shows(&app, "Its commits"));
        let commit_label = format!("{short}  1 file(s)");
        assert!(shows(&app, &commit_label));

        // Leave an in-progress comment draft to verify PickCommit clears `writing`.
        let _ = app.update(Message::Changes(Act::StartComment {
            path: "x".to_owned(),
            line: 1,
            removed: false,
            quote: "q".to_owned(),
        }));
        assert!(app.changes_page.writing.is_some());

        let picked = clicks(&app, &commit_label);
        assert!(matches!(&picked[..], [Message::Changes(Act::PickCommit(Some(s)))] if s == &sha));
        let task = app.update(picked.into_iter().next().unwrap());
        assert!(app.changes_page.writing.is_none());
        feed(&mut app, outputs(task));

        assert!(shows(&app, &format!("Commit {short}. 1 files, +1 −0.")));
        assert!(shows(&app, "commit_only.txt new"));
        assert!(app.changes_wants().iter().any(|w| matches!(
            w,
            Want::Diff {
                since: Since::Commit { sha: s, .. },
                path,
                ..
            } if s == &sha && path == "commit_only.txt"
        )));
    }

    /// Since the last commit, a new file is not offered for Undo, which would refuse it: the
    /// page says why. A changed file still is.
    #[test]
    fn a_new_file_since_the_last_commit_is_not_offered_for_undo() {
        let repo = TempRepo::new();
        let agent = worker_item("c3", &repo.0);
        let mut app = App::new(Some(Open::Changes(agent.id.clone())), Mode::LightGrey);
        app.changes_page.enter(&agent.id);
        let _ = app.update(Message::Watch(Update::Sight(Sight {
            items: vec![agent],
            ..Sight::default()
        })));
        let want = Want::Changed {
            worker_id: Some("c3".to_owned()),
            folder: repo.0.display().to_string(),
            session_file: None,
        };
        let file = |path: &str, status| FileSum {
            path: path.to_owned(),
            old_path: None,
            status,
            added: Some(1),
            removed: Some(0),
            its_own: true,
        };
        let _ = app.update(Message::View((
            want,
            Seen::Changed(Box::new(Changed {
                since: Since::LastCommit { folder: repo.0.clone() },
                copy: None,
                summary: Summary {
                    files: vec![file("made.rs", Status::Added), file("lib.rs", Status::Changed)],
                    ..Summary::default()
                },
                problem: None,
            })),
        )));
        let _ = app.update(Message::Changes(Act::PickFile("made.rs".to_owned())));
        assert!(!shows(&app, "Undo this file"));
        assert!(shows(
            &app,
            "Heron does not undo this file: it is not in the last commit, and Heron cannot tell whether you or the agent made it."
        ));
        let _ = app.update(Message::Changes(Act::PickFile("lib.rs".to_owned())));
        assert!(shows(&app, "Undo this file"));
    }

    #[test]
    fn pick_commit_shows_commit_files_instead_of_working_tree_files() {
        let repo = TempRepo::new();
        let _base = repo.commit_file("base.txt", "base\n", "init");
        let sha = repo.commit_file("committed.rs", "fn a() {}\n", "add committed");
        fs::write(repo.0.join("dirty.rs"), "fn dirty() {}\n").unwrap();

        let agent = worker_item("c2", &repo.0);
        let mut app = App::new(Some(Open::Changes(agent.id.clone())), Mode::LightGrey);
        app.changes_page.enter(&agent.id);
        let _ = app.update(Message::Watch(Update::Sight(Sight {
            items: vec![agent],
            ..Sight::default()
        })));
        let want = Want::Changed {
            worker_id: Some("c2".to_owned()),
            folder: repo.0.display().to_string(),
            session_file: None,
        };
        let _ = app.update(Message::View((
            want,
            Seen::Changed(Box::new(Changed {
                since: Since::LastCommit { folder: repo.0.clone() },
                copy: None,
                summary: Summary {
                    files: vec![FileSum {
                        path: "dirty.rs".to_owned(),
                        old_path: None,
                        status: Status::Added,
                        added: Some(1),
                        removed: Some(0),
                        its_own: true,
                    }],
                    commits: vec![AgentCommit {
                        sha: sha.clone(),
                        files: 1,
                    }],
                    ..Summary::default()
                },
                problem: None,
            })),
        )));
        assert!(shows(&app, "dirty.rs new"));
        let task = app.update(Message::Changes(Act::PickCommit(Some(sha))));
        feed(&mut app, outputs(task));
        assert!(shows(&app, "committed.rs new"));
        assert!(!shows(&app, "dirty.rs new"));

        let _ = app.update(Message::Changes(Act::PickCommit(None)));
        assert!(shows(&app, "dirty.rs new"));
    }

    /// A commit id that is not one (cut inside a letter, or short) is shown whole: cutting it in
    /// the middle of a letter would end the window each time the page is drawn.
    #[test]
    fn odd_commit_ids_are_drawn_without_ending_the_window() {
        let agent = worker_item("c3", Path::new("/tmp/work"));
        let mut app = App::new(Some(Open::Changes(agent.id.clone())), Mode::LightGrey);
        app.changes_page.enter(&agent.id);
        let _ = app.update(Message::Watch(Update::Sight(Sight {
            items: vec![agent],
            ..Sight::default()
        })));
        let odd = ["aaaaaaé", "abc"];
        let want = Want::Changed {
            worker_id: Some("c3".to_owned()),
            folder: "/tmp/work".to_owned(),
            session_file: None,
        };
        let _ = app.update(Message::View((
            want,
            Seen::Changed(Box::new(Changed {
                since: Since::LastCommit {
                    folder: "/tmp/work".into(),
                },
                copy: None,
                summary: Summary {
                    commits: odd
                        .iter()
                        .map(|sha| AgentCommit {
                            sha: (*sha).to_owned(),
                            files: 1,
                        })
                        .collect(),
                    ..Summary::default()
                },
                problem: None,
            })),
        )));
        for sha in odd {
            assert!(shows(&app, &format!("{sha}  1 file(s)")), "{sha}");
        }
        // The page's title names the open commit the same way, read or not.
        app.changes_page.open_commit = Some(odd[0].to_owned());
        assert!(shows(&app, "Commit aaaaaaé. Reading…"));
        let read = [Err("unreadable".to_owned()), Ok(Summary::default())];
        for (result, title) in read
            .into_iter()
            .zip(["Commit aaaaaaé.", "Commit aaaaaaé. 0 files, +0 −0."])
        {
            app.changes_page.commit_summaries.insert(odd[0].to_owned(), result);
            assert!(shows(&app, title), "{title}");
        }
    }

    #[test]
    fn send_comments_preserves_in_flight_edits_and_merges_on_failure() {
        static SENT: Mutex<Vec<String>> = Mutex::new(Vec::new());
        fn ok_keeper(_: &str, order: &Order) -> anyhow::Result<()> {
            if let Order::Say { text } = order {
                SENT.lock().unwrap().push(text.clone());
            }
            Ok(())
        }
        let agent = worker_item("s1", Path::new("/tmp/work"));
        let mut app = App::new(Some(Open::Changes(agent.id.clone())), Mode::LightGrey);
        app.keeper = ok_keeper;
        app.changes_page.enter(&agent.id);
        let _ = app.update(Message::Watch(Update::Sight(Sight {
            items: vec![agent.clone()],
            ..Sight::default()
        })));

        // Add first batch and start sending.
        app.changes_page.comments.push(Comment {
            path: "a.rs".to_owned(),
            line: 1,
            removed: false,
            quote: "q1".to_owned(),
            note: "first".to_owned(),
        });
        let _ = app.update(Message::Changes(Act::GeneralText("G1".to_owned())));
        let _ = app.update(Message::Changes(Act::Undone {
            item: agent.id.clone(),
            path: "u1.rs".to_owned(),
            to: Back::Start,
            result: Ok("Put back".to_owned()),
        }));
        let send_task = app.update(Message::Changes(Act::SendComments));
        assert!(app.changes_page.sending.is_some());
        // Second SendComments while in flight is ignored.
        let dup_task = app.update(Message::Changes(Act::SendComments));
        assert!(outputs(dup_task).is_empty());

        // Type new comment, general edit, and undo while the first send is in flight.
        app.changes_page.comments.push(Comment {
            path: "b.rs".to_owned(),
            line: 2,
            removed: false,
            quote: "q2".to_owned(),
            note: "second".to_owned(),
        });
        let _ = app.update(Message::Changes(Act::GeneralText("G2".to_owned())));
        let _ = app.update(Message::Changes(Act::Undone {
            item: agent.id.clone(),
            path: "u2.rs".to_owned(),
            to: Back::Start,
            result: Ok("Put back".to_owned()),
        }));

        // First send completes Ok: in-flight edits must survive!
        feed(&mut app, outputs(send_task));
        assert!(app.changes_page.sending.is_none());
        assert_eq!(app.changes_page.comments.len(), 1);
        assert_eq!(app.changes_page.comments[0].note, "second");
        assert_eq!(app.changes_page.general, "G2");
        assert_eq!(app.changes_page.undone.len(), 1);
        assert_eq!(app.changes_page.undone[0].path, "u2.rs");

        // Now send fails: failed snapshot merges with newer edits without overwriting them.
        let send2 = app.update(Message::Changes(Act::SendComments));
        app.changes_page.comments.push(Comment {
            path: "c.rs".to_owned(),
            line: 3,
            removed: false,
            quote: "q3".to_owned(),
            note: "third".to_owned(),
        });
        let _ = app.update(Message::Changes(Act::GeneralText("G3".to_owned())));
        let _ = app.update(Message::Changes(Act::Undone {
            item: agent.id.clone(),
            path: "u3.rs".to_owned(),
            to: Back::Start,
            result: Ok("Put back".to_owned()),
        }));
        let _ = outputs(send2);
        let _ = app.update(Message::Changes(Act::CommentsSent(
            agent.id,
            Err("network error".to_owned()),
        )));
        assert!(app.changes_page.sending.is_none());
        let notes: Vec<&str> = app.changes_page.comments.iter().map(|c| c.note.as_str()).collect();
        assert_eq!(notes, vec!["second", "third"]);
        assert_eq!(app.changes_page.general, "G2\nG3");
        let undone: Vec<&str> = app.changes_page.undone.iter().map(|u| u.path.as_str()).collect();
        assert_eq!(undone, vec!["u2.rs", "u3.rs"]);
    }

    #[test]
    fn stale_shown_reply_for_other_item_is_ignored() {
        let mut app = App::new(Some(Open::Changes("process:1".to_owned())), Mode::LightGrey);
        app.changes_page.enter("process:1");
        let _ = app.update(Message::Changes(Act::Shown("process:2".to_owned(), Ok(String::new()))));
        assert_eq!(app.changes_page.note, None);
        let _ = app.update(Message::Changes(Act::Shown("process:1".to_owned(), Ok(String::new()))));
        assert_eq!(app.changes_page.note.as_deref(), Some("Shown in Tern."));
    }
}

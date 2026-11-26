//! A question an agent asks, as the HTML form OMP's `ask` tool sends. It is read into texts and
//! fields, drawn on the sheet, and answered with the `data` object the agent takes back.
//!
//! The rules are OMP's (its RPC protocol, "Extension UI Sub-Protocol"). A reply that breaks one
//! fails the agent's whole question, with no second try, so the form is read the way OMP reads
//! it, and every check OMP makes on a reply is made here first, the same way.

use std::{
    collections::{HashMap, HashSet},
    sync::LazyLock,
};

use iced::{
    Element, Fill,
    widget::{Column, Row, checkbox, container, pick_list, radio, row, text::Wrapping, text_editor, text_input},
};
use regex::Regex;
use scraper::{ElementRef, Html, Node};
use serde_json::{Map, Value};

use crate::look::{self, ON_VIEW, ON_VIEW_SOFT, Square};

/// Space between the parts of a question: its texts and its fields.
const GAP: f32 = look::S16;
/// Space inside one field: between its label, its answers and what is wrong with it.
const NEAR: f32 = look::S8;
/// How far the items of a list stand in.
const INDENT: f32 = look::S12;
/// Space between the cells of a table row.
const CELL_GAP: f32 = look::S12;
/// The height of a field that takes several lines.
const AREA_HEIGHT: f32 = 96.0;
/// Maximum DOM recursion depth while reading HTML forms, so deeply nested tags cannot exhaust stack.
const MAX_DOM_DEPTH: usize = 64;
/// Maximum raw `pattern` attribute length (bytes) before JS-to-Rust regex translation.
const MAX_PATTERN_BYTES: usize = 2048;
/// Maximum compiled regex size (bytes) accepted for a field `pattern`.
const MAX_REGEX_SIZE: usize = 256 * 1024;

/// Elements that show nothing.
const UNSEEN: &[&str] = &[
    "button", "head", "iframe", "link", "meta", "noscript", "script", "style", "template", "title",
];
/// Elements that stand on lines of their own.
const BLOCKS: &[&str] = &[
    "address",
    "article",
    "aside",
    "blockquote",
    "dd",
    "details",
    "div",
    "dl",
    "dt",
    "figure",
    "figcaption",
    "footer",
    "header",
    "li",
    "main",
    "nav",
    "p",
    "section",
];
/// Elements that are headings.
const HEADINGS: &[&str] = &["h1", "h2", "h3", "h4", "h5", "h6", "summary"];
/// Elements whose words are typed into a shell.
const CODE: &[&str] = &["code", "kbd", "samp", "tt"];
/// Elements that take an answer.
const CONTROLS: &[&str] = &["input", "select", "textarea"];

/// Said under a field when the one value sent under its name is not one it can take: another
/// field, or a hidden value, has the same name.
const SHARED: &str = "Another part of this form has the same name, so this answer cannot be sent as it is.";

/// The spaces of the agent's JavaScript, `\s` in its patterns, as a set of the regex crate.
const JS_SPACES: &str =
    r"\t\n\x0B\x0C\r\x20\xA0\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}";

/// A question an agent asks, as the HTML form OMP's `ask` tool sends.
#[derive(Clone, Debug)]
pub struct Form {
    /// What the form shows, in order.
    blocks: Vec<Block>,
    /// The controls that take an answer, in the order they first appear.
    fields: Vec<Field>,
    /// The hidden inputs, by name: sent as they are, never drawn.
    hidden: Vec<(String, String)>,
}

/// One part of what a form shows.
#[derive(Clone, Debug)]
enum Block {
    /// A legend or another heading. `legend` tells the two apart, for the headline.
    Heading { text: String, legend: bool },
    /// A paragraph. `<br>` breaks it into lines.
    Text(String),
    /// What is typed into a shell: a `<pre>`, or a paragraph that is all `<code>`.
    Code(String),
    /// The items of a list.
    List(Vec<String>),
    /// The rows of a table, each a list of cells.
    Table(Vec<Vec<String>>),
    /// The field at this place in `Form::fields`.
    Field(usize),
}

/// One question of a form: the controls that send one answer under one name.
#[derive(Clone, Debug)]
struct Field {
    /// What the answer is sent under. A field without a name is never sent, so it is not drawn.
    name: String,
    /// The field's own label. Radios and checkboxes have one on each answer instead.
    label: String,
    required: bool,
    kind: Kind,
}

#[derive(Clone, Debug)]
enum Kind {
    /// Radios, checkboxes or a `<select>`.
    Choice {
        offers: Vec<Offer>,
        /// Only one answer can be picked: radios, or a `<select>` without `multiple`.
        one: bool,
        /// A `<select>`, drawn as a list.
        list: bool,
        /// A free-text "Other" answer is offered.
        other: bool,
    },
    /// A field to type into.
    Text {
        /// The input's `type`, such as `text`, `email` or `number`; `textarea` for a textarea.
        input: String,
        /// What it holds before anything is typed.
        value: String,
        placeholder: String,
        /// The smallest and largest number a `number` or `range` field takes.
        min: Option<f64>,
        max: Option<f64>,
        /// The fewest and most characters it takes.
        shortest: Option<f64>,
        longest: Option<f64>,
        /// The `pattern` the whole answer must match.
        pattern: Option<Regex>,
        /// The field's `title`: what a browser says when the pattern is not matched.
        hint: Option<String>,
    },
}

/// One answer a choice offers.
#[derive(Clone, Debug)]
struct Offer {
    /// What is sent when it is picked.
    value: String,
    /// What it is called on the sheet.
    label: String,
    /// Picked before anything is done.
    checked: bool,
    /// Shown, but it cannot be picked and is never sent.
    disabled: bool,
}

impl Field {
    /// Only one answer can be picked: radios, or a `<select>` without `multiple`.
    fn one(&self) -> bool {
        matches!(self.kind, Kind::Choice { one: true, .. })
    }

    /// The answer is a list: checkboxes, or a `<select multiple>`, with two answers or more.
    fn many(&self) -> bool {
        matches!(&self.kind, Kind::Choice { offers, one: false, .. } if offers.len() >= 2)
    }

    /// The answer is a number: an `<input type="number">` or `range`.
    fn numeric(&self) -> bool {
        matches!(&self.kind, Kind::Text { input, .. } if input == "number" || input == "range")
    }
}

impl Form {
    /// Reads a form the way OMP reads it. It never fails: what it does not know shows as its text.
    pub fn parse(html: &str) -> Form {
        let document = Html::parse_fragment(&omp_references(html));
        let top = document.root_element();
        let root = top
            .descendent_elements()
            .find(|element| element.value().name() == "form")
            .unwrap_or(top);
        let mut reader = Reader::new(root);
        reader.walk(root, false, 0);
        reader.finish()
    }

    /// The question in a few words, for the wall and the list of questions: the first legend,
    /// else the first text, else the first field's label. One line, whitespace collapsed.
    pub fn headline(&self) -> String {
        let legend = self.blocks.iter().find_map(|block| match block {
            Block::Heading { text, legend: true } => Some(text.as_str()),
            _ => None,
        });
        let text = self.blocks.iter().find_map(|block| match block {
            Block::Heading { text, .. } | Block::Text(text) => Some(text.as_str()),
            _ => None,
        });
        let mut named = self.fields.iter().filter(|field| !field.name.is_empty());
        let label = named
            .clone()
            .map(|field| field.label.as_str())
            .find(|label| !label.is_empty());
        let name = named.next().map(|field| field.name.as_str());
        one_line(legend.or(text).or(label).or(name).unwrap_or_default())
    }

    /// The whole question as plain lines, for an agent whose question can only be answered in
    /// its own terminal: texts and headings at depth 0, each field's label at depth 0 and its
    /// options at depth 1.
    pub fn lines(&self) -> Vec<(u8, String)> {
        let mut lines = Vec::new();
        for block in &self.blocks {
            match block {
                Block::Heading { text, .. } | Block::Text(text) => lines.extend(
                    text.lines()
                        .filter(|line| !line.is_empty())
                        .map(|line| (0, line.to_owned())),
                ),
                Block::Code(text) => lines.extend(text.lines().map(|line| (0, line.to_owned()))),
                Block::List(items) => lines.extend(items.iter().map(|item| (0, one_line(item)))),
                Block::Table(rows) => lines.extend(
                    rows.iter()
                        .map(|cells| cells.iter().filter(|cell| !cell.is_empty()).map(|cell| one_line(cell)))
                        .map(|cells| (0, cells.collect::<Vec<_>>().join(" · ")))
                        .filter(|(_, line)| !line.is_empty()),
                ),
                Block::Field(at) => {
                    let Some(field) = self.fields.get(*at).filter(|field| !field.name.is_empty()) else {
                        continue;
                    };
                    if !field.label.is_empty() {
                        lines.push((0, one_line(&field.label)));
                    }
                    if let Kind::Choice { offers, .. } = &field.kind {
                        lines.extend(offers.iter().map(|offer| (1, one_line(&offer.label))));
                    }
                }
            }
        }
        lines
    }
}

/// Reads the elements of a form into a `Form`, in order, as OMP's own form reader does.
struct Reader<'a> {
    form: Form,
    /// The words read since the last block ended. Spaces in the HTML are spaces here; only
    /// `<br>` puts a line break in.
    run: String,
    /// Whether some of `run` is outside `<code>` and its kin.
    plain: bool,
    /// The field each group of radios or of checkboxes became, by whether they are checkboxes
    /// and by name.
    groups: HashMap<(bool, &'a str), usize>,
    /// The `<label for=…>` of each control that has an id. It is read as that control's label,
    /// not as text.
    labels: HashMap<&'a str, ElementRef<'a>>,
}

impl<'a> Reader<'a> {
    fn new(root: ElementRef<'a>) -> Self {
        let ids: HashSet<&str> = root
            .descendent_elements()
            .filter(is_control)
            .filter_map(|control| control.attr("id"))
            .filter(|id| !id.is_empty())
            .collect();
        let mut labels = HashMap::new();
        for label in root
            .descendent_elements()
            .filter(|element| element.value().name() == "label")
        {
            if let Some(id) = label.attr("for")
                && ids.contains(id)
            {
                labels.entry(id).or_insert(label);
            }
        }
        Reader {
            form: Form {
                blocks: Vec::new(),
                fields: Vec::new(),
                hidden: Vec::new(),
            },
            run: String::new(),
            plain: false,
            groups: HashMap::new(),
            labels,
        }
    }

    fn finish(mut self) -> Form {
        self.flush();
        // Radio and checkbox groups of two answers or more take a typed "Other" answer, unless
        // one of their answers already is "Other".
        for field in &mut self.form.fields {
            if let Kind::Choice {
                offers,
                list: false,
                other,
                ..
            } = &mut field.kind
            {
                *other = offers.len() >= 2 && !offers.iter().any(|offer| is_other(&offer.label));
            }
        }
        self.form
    }

    fn walk(&mut self, parent: ElementRef<'a>, code: bool, depth: usize) {
        self.walk_except(parent, None, code, depth);
    }

    /// Reads what is inside `parent`, but for `skip`.
    fn walk_except(&mut self, parent: ElementRef<'a>, skip: Option<ElementRef<'a>>, code: bool, depth: usize) {
        if depth >= MAX_DOM_DEPTH {
            return;
        }
        for child in parent.children() {
            match ElementRef::wrap(child) {
                Some(element) if Some(element) == skip => {}
                Some(element) => self.element(element, code, depth + 1),
                None => {
                    if let Node::Text(text) = child.value() {
                        self.push_text(text, code);
                    }
                }
            }
        }
    }

    fn element(&mut self, element: ElementRef<'a>, code: bool, depth: usize) {
        if depth >= MAX_DOM_DEPTH {
            return;
        }
        let tag = element.value().name();
        match tag {
            "br" => self.run.push('\n'),
            "hr" => self.flush(),
            "input" | "select" | "textarea" => self.field(element, String::new()),
            "label" => self.label(element, code, depth),
            "fieldset" => self.fieldset(element, depth),
            "legend" => self.heading(element, true, depth),
            "ul" | "ol" => self.list(element, depth),
            "pre" => self.pre(element),
            "table" => self.table(element, depth),
            "img" => self.picture(element.attr("alt").unwrap_or_default()),
            "svg" => {
                let title = element
                    .child_elements()
                    .find(|child| child.value().name() == "title")
                    .map(|title| title.text().collect::<String>());
                let label = element.attr("aria-label").filter(|label| !label.trim().is_empty());
                self.picture(label.or(title.as_deref()).unwrap_or_default());
            }
            _ if UNSEEN.contains(&tag) => {}
            _ if HEADINGS.contains(&tag) => self.heading(element, false, depth),
            _ if BLOCKS.contains(&tag) => {
                self.flush();
                self.walk(element, code, depth);
                self.flush();
            }
            _ => self.walk(element, code || CODE.contains(&tag), depth),
        }
    }

    fn push_text(&mut self, text: &str, code: bool) {
        if !code && text.chars().any(|c| !is_space(c)) {
            self.plain = true;
        }
        self.run.extend(text.chars().map(space));
    }

    /// The words read so far, tidied, and a fresh start.
    fn take(&mut self) -> String {
        self.plain = false;
        tidy(&std::mem::take(&mut self.run))
    }

    /// Ends the paragraph being read.
    fn flush(&mut self) {
        let plain = self.plain;
        let text = self.take();
        if !text.is_empty() {
            self.form
                .blocks
                .push(if plain { Block::Text(text) } else { Block::Code(text) });
        }
    }

    fn heading(&mut self, element: ElementRef<'a>, legend: bool, depth: usize) {
        if depth >= MAX_DOM_DEPTH {
            return;
        }
        self.flush();
        self.walk(element, false, depth);
        let text = self.take();
        if !text.is_empty() {
            self.form.blocks.push(Block::Heading { text, legend });
        }
    }

    /// A picture shows as the words that stand for it.
    fn picture(&mut self, alt: &str) {
        self.flush();
        let alt = one_line(alt);
        if !alt.is_empty() {
            self.form.blocks.push(Block::Text(alt));
        }
    }

    fn pre(&mut self, element: ElementRef<'a>) {
        self.flush();
        let text: String = element.text().collect();
        let text = text.strip_prefix('\n').unwrap_or(&text).trim_end();
        if !text.is_empty() {
            self.form.blocks.push(Block::Code(text.to_owned()));
        }
    }

    fn list(&mut self, list: ElementRef<'a>, depth: usize) {
        if depth >= MAX_DOM_DEPTH {
            return;
        }
        self.flush();
        if has_control(list) {
            self.walk(list, false, depth);
            self.flush();
            return;
        }
        let items: Vec<String> = list
            .child_elements()
            .filter(|item| item.value().name() == "li")
            .map(words)
            .filter(|item| !item.is_empty())
            .collect();
        if !items.is_empty() {
            self.form.blocks.push(Block::List(items));
        }
    }

    fn fieldset(&mut self, fieldset: ElementRef<'a>, depth: usize) {
        if depth >= MAX_DOM_DEPTH {
            return;
        }
        self.flush();
        let legend = fieldset.child_elements().find(|child| child.value().name() == "legend");
        if let Some(legend) = legend {
            self.heading(legend, true, depth + 1);
        }
        self.walk_except(fieldset, legend, false, depth);
        self.flush();
    }

    fn label(&mut self, label: ElementRef<'a>, code: bool, depth: usize) {
        if depth >= MAX_DOM_DEPTH {
            return;
        }
        // A label that names a control by its id is read with that control. OMP passes over it
        // whole, controls inside included; so does this reader, or the agent would be sent an
        // answer to a field it does not know.
        if let Some(id) = label.attr("for")
            && self.labels.get(id) == Some(&label)
        {
            return;
        }
        let controls: Vec<ElementRef<'a>> = label.descendent_elements().filter(is_control).collect();
        if controls.is_empty() {
            self.walk(label, code, depth);
            return;
        }
        self.flush();
        let text = words(label);
        for control in controls {
            self.field(control, text.clone());
        }
    }

    /// A table without controls is a table. In one with controls, each row is a line of the
    /// cells' words, followed by the row's controls, each labelled by its cell or its column.
    fn table(&mut self, table: ElementRef<'a>, depth: usize) {
        if depth >= MAX_DOM_DEPTH {
            return;
        }
        self.flush();
        let rows: Vec<ElementRef<'a>> = table
            .descendent_elements()
            .filter(|row| row.value().name() == "tr" && closest(*row, "table") == Some(table))
            .collect();
        let cells = |row: ElementRef<'a>| -> Vec<ElementRef<'a>> {
            row.child_elements()
                .filter(|cell| matches!(cell.value().name(), "td" | "th"))
                .collect()
        };
        if !has_control(table) {
            let rows: Vec<Vec<String>> = rows
                .into_iter()
                .map(|row| cells(row).into_iter().map(words).collect::<Vec<_>>())
                .filter(|row| !row.is_empty())
                .collect();
            if !rows.is_empty() {
                self.form.blocks.push(Block::Table(rows));
            }
            return;
        }
        let mut heads: Vec<String> = Vec::new();
        for row in rows {
            let row_cells = cells(row);
            if row_cells.iter().all(|cell| cell.value().name() == "th") && !has_control(row) {
                heads = row_cells.into_iter().map(words).collect();
                continue;
            }
            let said: Vec<String> = row_cells
                .iter()
                .filter(|cell| !has_control(**cell))
                .map(|cell| words(*cell))
                .filter(|text| !text.is_empty())
                .collect();
            if !said.is_empty() {
                self.form.blocks.push(Block::Text(said.join(" · ")));
            }
            for (column, cell) in row_cells.into_iter().enumerate() {
                for control in cell.descendent_elements().filter(is_control) {
                    let label = control
                        .ancestors()
                        .filter_map(ElementRef::wrap)
                        .take_while(|inside| *inside != cell)
                        .find(|inside| inside.value().name() == "label");
                    let mut label = words(label.unwrap_or(cell));
                    if label.is_empty() {
                        label = heads.get(column).cloned().unwrap_or_default();
                    }
                    self.field(control, label);
                }
            }
        }
    }

    /// The label a control has of its own: its `<label for=…>`, else its `aria-label` or `title`.
    fn own_label(&self, control: ElementRef<'a>) -> String {
        if let Some(id) = control.attr("id")
            && let Some(label) = self.labels.get(id)
        {
            return words(*label);
        }
        one_line(
            control
                .attr("aria-label")
                .or_else(|| control.attr("title"))
                .unwrap_or_default(),
        )
    }

    /// Reads one control. `label` is the text of the label around it, if any.
    fn field(&mut self, control: ElementRef<'a>, label: String) {
        let label = if label.is_empty() {
            self.own_label(control)
        } else {
            label
        };
        let name = control.attr("name").unwrap_or_default();
        let required = control.attr("required").is_some();
        let kind = match control.value().name() {
            "select" => {
                let one = control.attr("multiple").is_none();
                let mut offers: Vec<Offer> = control
                    .descendent_elements()
                    .filter(|option| option.value().name() == "option")
                    .map(|option| {
                        let text = one_line(&option.text().collect::<String>());
                        Offer {
                            value: option.attr("value").map_or_else(|| text.clone(), str::to_owned),
                            label: text,
                            checked: option.attr("selected").is_some(),
                            disabled: option.attr("disabled").is_some(),
                        }
                    })
                    .collect();
                // A list that picks one always shows one: its first answer that can be picked.
                if one
                    && !offers.iter().any(|offer| offer.checked)
                    && let Some(first) = offers.iter_mut().find(|offer| !offer.disabled)
                {
                    first.checked = true;
                }
                Kind::Choice {
                    offers,
                    one,
                    list: true,
                    other: false,
                }
            }
            "textarea" => Kind::Text {
                input: "textarea".to_owned(),
                value: control.text().collect(),
                placeholder: control.attr("placeholder").unwrap_or_default().to_owned(),
                min: None,
                max: None,
                shortest: control.attr("minlength").and_then(number),
                longest: control.attr("maxlength").and_then(number),
                pattern: None,
                hint: None,
            },
            _ => {
                let input = control.attr("type").unwrap_or("text").to_ascii_lowercase();
                let value = control.attr("value");
                match input.as_str() {
                    "button" | "file" | "image" | "reset" | "submit" => return,
                    "hidden" => {
                        if !name.is_empty() {
                            self.form
                                .hidden
                                .push((name.to_owned(), value.unwrap_or_default().to_owned()));
                        }
                        return;
                    }
                    "radio" | "checkbox" => {
                        self.flush();
                        let offer = Offer {
                            value: value.unwrap_or("on").to_owned(),
                            label: if label.is_empty() {
                                value.unwrap_or(name).to_owned()
                            } else {
                                label
                            },
                            checked: control.attr("checked").is_some(),
                            disabled: control.attr("disabled").is_some(),
                        };
                        // Radios, and checkboxes, of one name anywhere in the form are one field.
                        let key = (input == "checkbox", name);
                        if let Some(&at) = self.groups.get(&key)
                            && let Some(Field {
                                required: needed,
                                kind: Kind::Choice { offers, .. },
                                ..
                            }) = self.form.fields.get_mut(at)
                        {
                            offers.push(offer);
                            *needed |= required;
                            return;
                        }
                        self.groups.insert(key, self.form.fields.len());
                        self.push(Field {
                            name: name.to_owned(),
                            label: String::new(),
                            required,
                            kind: Kind::Choice {
                                offers: vec![offer],
                                one: input == "radio",
                                list: false,
                                other: false,
                            },
                        });
                        return;
                    }
                    _ => Kind::Text {
                        input,
                        value: value.unwrap_or_default().to_owned(),
                        placeholder: control.attr("placeholder").unwrap_or_default().to_owned(),
                        min: control.attr("min").and_then(number),
                        max: control.attr("max").and_then(number),
                        shortest: control.attr("minlength").and_then(number),
                        longest: control.attr("maxlength").and_then(number),
                        // A pattern the agent or the regex crate cannot read is left out, as the
                        // agent leaves out one it cannot read.
                        pattern: control
                            .attr("pattern")
                            .filter(|pattern| !pattern.is_empty() && pattern.len() <= MAX_PATTERN_BYTES)
                            .and_then(js_pattern)
                            .and_then(|pattern| {
                                regex::RegexBuilder::new(&format!("^(?:{pattern})$"))
                                    .size_limit(MAX_REGEX_SIZE)
                                    .build()
                                    .ok()
                            }),
                        hint: control.attr("title").map(one_line).filter(|hint| !hint.is_empty()),
                    },
                }
            }
        };
        // A field to type into is called by its name when nothing else names it.
        let label = match kind {
            Kind::Text { .. } if label.is_empty() => readable(name),
            _ => label,
        };
        self.flush();
        self.push(Field {
            name: name.to_owned(),
            label,
            required,
            kind,
        });
    }

    fn push(&mut self, field: Field) {
        self.form.blocks.push(Block::Field(self.form.fields.len()));
        self.form.fields.push(field);
    }
}

/// What has been answered so far, starting from the form's own defaults (checked, selected,
/// value, a textarea's text).
pub struct Answers {
    /// One for each field of the form, in the same order.
    given: Vec<Given>,
    /// What is wrong with each field, as the last `submit` found.
    problems: Vec<Option<String>>,
}

/// The answer to one field so far.
enum Given {
    Choice {
        /// Which answers are picked.
        picked: Vec<bool>,
        /// Which answers can be picked at all.
        open: Vec<bool>,
        /// Only one can be picked.
        one: bool,
        /// The words typed as the "Other" answer.
        other: String,
    },
    Line(String),
    Area(text_editor::Content),
}

/// Something done to the answers on the sheet. The numbers are places: of the field in the
/// form, then of the answer in the field.
#[derive(Clone, Debug)]
pub enum Change {
    /// An answer was picked, the only one its field can have.
    Pick(usize, usize),
    /// An answer was ticked or unticked.
    Toggle(usize, usize, bool),
    /// The "Other" answer was typed into.
    Other(usize, String),
    /// A one-line field was typed into.
    Line(usize, String),
    /// A field of several lines was typed into, or its cursor moved.
    Area(usize, text_editor::Action),
}

impl Answers {
    pub fn new(form: &Form) -> Self {
        let given = form
            .fields
            .iter()
            .map(|field| match &field.kind {
                Kind::Choice { offers, one, .. } => {
                    let mut picked: Vec<bool> = offers.iter().map(|offer| offer.checked && !offer.disabled).collect();
                    // Of several radios checked, the agent's own defaults keep the first.
                    if *one && let Some(first) = picked.iter().position(|pick| *pick) {
                        for (at, pick) in picked.iter_mut().enumerate() {
                            *pick = at == first;
                        }
                    }
                    Given::Choice {
                        picked,
                        open: offers.iter().map(|offer| !offer.disabled).collect(),
                        one: *one,
                        other: String::new(),
                    }
                }
                Kind::Text { input, value, .. } if input == "textarea" => {
                    Given::Area(text_editor::Content::with_text(value))
                }
                Kind::Text { value, .. } => Given::Line(value.clone()),
            })
            .collect();
        Answers {
            given,
            problems: vec![None; form.fields.len()],
        }
    }

    pub fn apply(&mut self, change: Change) {
        let at = match &change {
            Change::Pick(at, _)
            | Change::Toggle(at, _, _)
            | Change::Other(at, _)
            | Change::Line(at, _)
            | Change::Area(at, _) => *at,
        };
        // Moving the cursor about is not a new answer.
        let edited = !matches!(&change, Change::Area(_, action) if !action.is_edit());
        match (self.given.get_mut(at), change) {
            (
                Some(Given::Choice {
                    picked,
                    open,
                    one: true,
                    other,
                }),
                Change::Pick(_, offer),
            ) if open.get(offer) == Some(&true) => {
                for (place, pick) in picked.iter_mut().enumerate() {
                    *pick = place == offer;
                }
                // One answer at a time: picking one drops the typed one.
                other.clear();
            }
            (
                Some(Given::Choice {
                    picked,
                    open,
                    one: false,
                    ..
                }),
                Change::Toggle(_, offer, on),
            ) if open.get(offer) == Some(&true) => {
                if let Some(pick) = picked.get_mut(offer) {
                    *pick = on;
                }
            }
            (Some(Given::Choice { picked, one, other, .. }), Change::Other(_, text)) => {
                // One answer at a time: typing one drops the picked one.
                if *one && !blank(&text) {
                    picked.fill(false);
                }
                *other = text;
            }
            (Some(Given::Line(line)), Change::Line(_, text)) => *line = text,
            (Some(Given::Area(content)), Change::Area(_, action)) => content.perform(action),
            _ => return,
        }
        if edited && let Some(problem) = self.problems.get_mut(at) {
            *problem = None;
        }
    }

    /// The `data` object OMP takes as the reply, or `None` when a field breaks one of the form's
    /// constraints; then each such field's problem is kept and shown under it by `view`.
    pub fn submit(&mut self, form: &Form) -> Option<Map<String, Value>> {
        let mut problems: Vec<Option<String>> = vec![None; form.fields.len()];
        let own: Vec<Option<Value>> = form
            .fields
            .iter()
            .zip(&self.given)
            .zip(&mut problems)
            .map(|((field, given), problem)| {
                answer(field, given).unwrap_or_else(|why| {
                    *problem = Some(why);
                    None
                })
            })
            .collect();

        // Hidden values first; a field's answer under the same name takes their place. Of
        // fields sharing a name, the last that says something is sent.
        let mut data = Map::new();
        for (name, value) in &form.hidden {
            data.insert(name.clone(), Value::String(value.clone()));
        }
        let mut said = HashSet::new();
        for (field, value) in form.fields.iter().zip(&own) {
            let Some(value) = value.as_ref().filter(|_| !field.name.is_empty()) else {
                continue;
            };
            let empty = match value {
                Value::String(text) => text.is_empty(),
                Value::Array(items) => items.is_empty(),
                _ => false,
            };
            if !empty || !said.contains(field.name.as_str()) {
                data.insert(field.name.clone(), value.clone());
                if !empty {
                    said.insert(field.name.as_str());
                }
            }
        }

        // Then the reply is read back the way the agent reads it, field by field.
        for (at, field) in form.fields.iter().enumerate() {
            if field.name.is_empty() || problems.get(at).is_some_and(Option::is_some) {
                continue;
            }
            let entry = data.get(&field.name);
            let hidden = form.hidden.iter().rev().find(|(name, _)| *name == field.name);
            let hidden = hidden.map(|(_, value)| value.as_str());
            let taken = read(field, entry, hidden);
            let mut kin = form.fields.iter().filter(|other| other.name == field.name);
            let why = if taken.is_none() && !kin.any(|other| read(other, entry, hidden).is_some()) {
                Some(SHARED.to_owned())
            } else {
                // A field of a shared name that cannot take the value counts as unanswered.
                let value = taken.unwrap_or_else(|| read(field, None, None).flatten());
                let its_own = own.get(at) == Some(&value);
                fault(field, value.as_ref()).map(|why| if its_own { why } else { SHARED.to_owned() })
            };
            if let Some(problem) = problems.get_mut(at) {
                *problem = why;
            }
        }

        let fine = problems.iter().all(Option::is_none);
        self.problems = problems;
        fine.then_some(data)
    }
}

/// What `given` sends as the answer to `field` (nothing for an empty number, or a radio not
/// picked), or why it cannot be sent at all.
fn answer(field: &Field, given: &Given) -> Result<Option<Value>, String> {
    match (&field.kind, given) {
        (
            Kind::Choice {
                offers, other: offered, ..
            },
            Given::Choice { picked, other, .. },
        ) => {
            let mut picked = picked.clone();
            let mut extra = None;
            let typed = js_trim(other);
            if *offered && !typed.is_empty() {
                // Typed words that are the value of an answer are that answer, as the agent
                // reads them.
                match find(offers, typed) {
                    Some(at) if offers.get(at).is_some_and(|offer| offer.disabled) => {
                        return Err("That answer cannot be picked here.".to_owned());
                    }
                    Some(at) => {
                        if field.one() {
                            picked.fill(false);
                        }
                        if let Some(pick) = picked.get_mut(at) {
                            *pick = true;
                        }
                    }
                    None => extra = Some(typed),
                }
            }
            Ok(choice_value(field, &picked, extra))
        }
        (Kind::Text { .. }, Given::Line(text)) if field.numeric() => {
            if blank(text) {
                return Ok(None);
            }
            number(text)
                .map(|n| Some(json_number(n)))
                .ok_or_else(|| "Write a number.".to_owned())
        }
        (Kind::Text { .. }, Given::Line(text)) => Ok(Some(Value::String(text.clone()))),
        (Kind::Text { .. }, Given::Area(content)) => Ok(Some(Value::String(content.text()))),
        _ => Ok(None),
    }
}

/// What a choice sends for the answers `picked` and the "Other" words `extra`: one value, or a
/// list for a field that takes several. Disabled answers are never sent.
fn choice_value(field: &Field, picked: &[bool], extra: Option<&str>) -> Option<Value> {
    let Kind::Choice { offers, other, .. } = &field.kind else {
        return None;
    };
    let extra = extra
        .filter(|_| *other)
        .map(js_trim)
        .filter(|text| !text.is_empty())
        .map(Value::from);
    let mut values = offers
        .iter()
        .zip(picked)
        .filter(|(offer, pick)| **pick && !offer.disabled)
        .map(|(offer, _)| Value::String(offer.value.clone()));
    if field.many() {
        Some(Value::Array(values.chain(extra).collect()))
    } else {
        extra.or_else(|| values.next())
    }
}

/// The place of the answer whose value is `value`, one that can be picked first.
fn find(offers: &[Offer], value: &str) -> Option<usize> {
    offers
        .iter()
        .position(|offer| !offer.disabled && offer.value == value)
        .or_else(|| offers.iter().position(|offer| offer.value == value))
}

/// The answer the agent reads for `field` out of `entry`, the one value sent under its name
/// (`hidden` is a hidden input's value under the same name), the way it reads a reply; `None`
/// when the field cannot take `entry` at all.
fn read(field: &Field, entry: Option<&Value>, hidden: Option<&str>) -> Option<Option<Value>> {
    let Kind::Choice { offers, .. } = &field.kind else {
        return match entry {
            None => Some(Some(kept(field, ""))),
            Some(Value::String(text)) => Some(Some(kept(field, text))),
            Some(Value::Number(n)) if field.numeric() => Some(Some(kept(field, &n.to_string()))),
            Some(_) => None,
        };
    };
    let Some(hidden) = hidden else {
        return read_choice(field, entry);
    };
    // The hidden value can come back as an echo, as a browser sends it beside the choice.
    let echo = match entry {
        Some(Value::Array(items)) => items.iter().position(|item| item.as_str() == Some(hidden)),
        Some(Value::String(text)) if text == hidden => Some(0),
        _ => None,
    };
    let Some(echo) = echo else {
        return read_choice(field, entry);
    };
    let rest = match entry {
        Some(Value::Array(items)) => {
            let mut items = items.clone();
            items.remove(echo);
            Some(Value::Array(items))
        }
        _ => None,
    };
    if rest.is_some() && !offers.iter().any(|offer| offer.value == hidden) {
        return read_choice(field, rest.as_ref());
    }
    read_choice(field, entry).or_else(|| read_choice(field, rest.as_ref()))
}

/// `read` for a choice, without a hidden value beside it.
fn read_choice(field: &Field, entry: Option<&Value>) -> Option<Option<Value>> {
    let Kind::Choice { offers, other, .. } = &field.kind else {
        return None;
    };
    let items: Vec<&Value> = match (entry, field.many()) {
        (None, _) => Vec::new(),
        (Some(Value::Array(items)), true) => items.iter().collect(),
        (Some(Value::Array(_)), false) | (Some(_), true) => return None,
        (Some(value), false) => vec![value],
    };
    let mut picked = vec![false; offers.len()];
    let mut extra = None;
    for item in items {
        let text = item.as_str()?;
        match find(offers, text) {
            Some(at) if offers.get(at).is_some_and(|offer| offer.disabled) => return None,
            Some(at) => match picked.get_mut(at) {
                Some(pick) if !*pick => *pick = true,
                _ => return None,
            },
            None if *other && extra.is_none() => extra = Some(text),
            None => return None,
        }
    }
    Some(choice_value(field, &picked, extra))
}

/// A typed answer as the agent keeps it: a number for a number field that holds one, else the
/// words.
fn kept(field: &Field, text: &str) -> Value {
    match number(text) {
        Some(n) if field.numeric() => json_number(n),
        _ => Value::String(text.to_owned()),
    }
}

/// What is wrong with `value` as the answer to `field`, in plain words: the checks the agent
/// makes on a reply.
fn fault(field: &Field, value: Option<&Value>) -> Option<String> {
    let Kind::Text {
        input,
        min,
        max,
        shortest,
        longest,
        pattern,
        hint,
        ..
    } = &field.kind
    else {
        let none = match value {
            None => true,
            Some(Value::Array(items)) => items.is_empty(),
            Some(_) => false,
        };
        let why = if field.many() {
            "Pick at least one."
        } else if field.one() {
            "Pick one."
        } else {
            "Tick this to answer."
        };
        return (field.required && none).then(|| why.to_owned());
    };
    let text = match value {
        None => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
    };
    if blank(&text) {
        return field.required.then(|| "Write an answer.".to_owned());
    }
    if field.numeric() {
        let Some(n) = number(&text) else {
            return Some("Write a number.".to_owned());
        };
        if let Some(min) = min
            && n < *min
        {
            return Some(format!("At least {min}."));
        }
        if let Some(max) = max
            && n > *max
        {
            return Some(format!("At most {max}."));
        }
    }
    // Counted as the agent counts them, in UTF-16 units: an emoji is two.
    let length = text.encode_utf16().count() as f64;
    if let Some(least) = shortest
        && length < *least
    {
        return Some(format!("Write at least {}.", characters(*least)));
    }
    if let Some(most) = longest
        && length > *most
    {
        return Some(format!("Write at most {}.", characters(*most)));
    }
    if input == "email" && !is_email(&text) {
        return Some("Write an email address, like name@example.com.".to_owned());
    }
    if input == "url" && !is_url(&text) {
        return Some("Write a whole address, like https://example.com.".to_owned());
    }
    if let Some(pattern) = pattern
        && !pattern.is_match(&text)
    {
        return Some(
            hint.clone()
                .unwrap_or_else(|| "Write it in the form the question asks for.".to_owned()),
        );
    }
    None
}

fn characters(count: f64) -> String {
    if count == 1.0 {
        "1 character".to_owned()
    } else {
        format!("{count} characters")
    }
}

/// The form drawn on the sheet (the view at the right of the window): its words first, then
/// each part that starts with a heading (a field and its legend, as a rule) in a hollow of its
/// own, so that every question stands apart.
pub fn view<'a>(form: &'a Form, answers: &'a Answers) -> Element<'a, Change> {
    let mut sheet: Column<'a, Change> = Column::new().spacing(NEAR).width(Fill);
    let mut part: Column<'a, Change> = Column::new().spacing(GAP);
    let mut empty = true;
    for block in &form.blocks {
        if matches!(block, Block::Heading { .. }) && !empty {
            sheet = sheet.push(look::sunk(
                std::mem::replace(&mut part, Column::new().spacing(GAP)),
                Square::Open,
            ));
        }
        let drawn: Element<'a, Change> = match block {
            Block::Heading { text, .. } => look::name(text.as_str(), ON_VIEW)
                .wrapping(Wrapping::WordOrGlyph)
                .into(),
            Block::Text(text) => said(text),
            Block::Code(text) => look::code(text.as_str()),
            Block::List(items) => Column::with_children(items.iter().map(|item| {
                row![
                    container(look::fact("•", ON_VIEW_SOFT)).width(INDENT + look::S8),
                    said(item)
                ]
                .into()
            }))
            .spacing(NEAR)
            .into(),
            Block::Table(rows) => Column::with_children(rows.iter().map(|cells| -> Element<'a, Change> {
                Row::with_children(cells.iter().map(|cell| -> Element<'a, Change> {
                    look::fact(cell.as_str(), ON_VIEW)
                        .wrapping(Wrapping::WordOrGlyph)
                        .width(Fill)
                        .into()
                }))
                .spacing(CELL_GAP)
                .into()
            }))
            .spacing(NEAR)
            .into(),
            Block::Field(at) => {
                let (Some(field), Some(given)) = (form.fields.get(*at), answers.given.get(*at)) else {
                    continue;
                };
                if field.name.is_empty() {
                    continue;
                }
                question(*at, field, given, answers.problems.get(*at).and_then(Option::as_ref))
            }
        };
        part = part.push(drawn);
        empty = false;
    }
    if !empty {
        sheet = sheet.push(look::sunk(part, Square::Open));
    }
    sheet.into()
}

/// Words that can run long, wrapped to the sheet.
fn said(text: &str) -> Element<'_, Change> {
    look::fact(text, ON_VIEW).wrapping(Wrapping::WordOrGlyph).into()
}

/// One field: its label, its answers or the place to type one, and what is wrong with it.
fn question<'a>(at: usize, field: &'a Field, given: &'a Given, problem: Option<&'a String>) -> Element<'a, Change> {
    let mut part: Column<'a, Change> = Column::new().spacing(NEAR);
    if !field.label.is_empty() {
        part = part.push(look::fact(field.label.as_str(), ON_VIEW_SOFT).wrapping(Wrapping::WordOrGlyph));
    }
    match (&field.kind, given) {
        (
            Kind::Choice {
                offers,
                one: true,
                list: true,
                ..
            },
            Given::Choice { picked, .. },
        ) => {
            let entries: Vec<Entry<'a>> = offers
                .iter()
                .enumerate()
                .map(|(place, offer)| Entry {
                    place,
                    label: offer.label.as_str(),
                })
                .collect();
            let chosen = picked
                .iter()
                .position(|pick| *pick)
                .and_then(|place| entries.get(place).cloned());
            part = part.push(
                pick_list(entries, chosen, move |entry: Entry<'a>| Change::Pick(at, entry.place))
                    .placeholder("Pick one")
                    .width(Fill)
                    .padding(look::FIELD_PAD)
                    .text_size(look::SMALL)
                    .font(look::DEFAULT_FONT)
                    .style(look::list)
                    .menu_style(look::menu),
            );
        }
        (
            Kind::Choice { offers, other, .. },
            Given::Choice {
                picked,
                one,
                other: typed,
                ..
            },
        ) => {
            let chosen = picked.iter().position(|pick| *pick);
            for (place, offer) in offers.iter().enumerate() {
                // A disabled radio still sends its pick, which `apply` does not take.
                let answer: Element<'a, Change> = if *one {
                    radio(offer.label.as_str(), place, chosen, move |place| {
                        Change::Pick(at, place)
                    })
                    .text_size(look::SMALL)
                    .font(look::DEFAULT_FONT)
                    .text_wrapping(Wrapping::WordOrGlyph)
                    .width(Fill)
                    .style(look::choice)
                    .into()
                } else {
                    checkbox(picked.get(place) == Some(&true))
                        .label(offer.label.as_str())
                        .on_toggle_maybe((!offer.disabled).then_some(move |on| Change::Toggle(at, place, on)))
                        .text_size(look::SMALL)
                        .font(look::DEFAULT_FONT)
                        .text_wrapping(Wrapping::WordOrGlyph)
                        .width(Fill)
                        .style(look::tick)
                        .into()
                };
                part = part.push(answer);
            }
            if *other {
                part = part.push(
                    text_input("Something else", typed)
                        .on_input(move |text| Change::Other(at, text))
                        .font(look::DEFAULT_FONT)
                        .size(look::SMALL)
                        .padding(look::FIELD_PAD)
                        .width(Fill)
                        .style(look::field),
                );
            }
        }
        (Kind::Text { input, placeholder, .. }, Given::Line(text)) => {
            let placeholder = if placeholder.is_empty() {
                shape(input)
            } else {
                placeholder.as_str()
            };
            part = part.push(
                text_input(placeholder, text)
                    .on_input(move |text| Change::Line(at, text))
                    .secure(input == "password")
                    .font(look::DEFAULT_FONT)
                    .size(look::SMALL)
                    .padding(look::FIELD_PAD)
                    .width(Fill)
                    .style(look::field),
            );
        }
        (Kind::Text { placeholder, .. }, Given::Area(content)) => {
            part = part.push(
                text_editor(content)
                    .placeholder(placeholder.as_str())
                    .on_action(move |action| Change::Area(at, action))
                    .font(look::DEFAULT_FONT)
                    .size(look::SMALL)
                    .padding(look::FIELD_PAD)
                    .height(AREA_HEIGHT)
                    .wrapping(Wrapping::WordOrGlyph)
                    .style(look::area),
            );
        }
        _ => {}
    }
    if let Some(why) = problem {
        part = part.push(look::fact(why.as_str(), ON_VIEW).wrapping(Wrapping::WordOrGlyph));
    }
    part.into()
}

/// One answer of a `<select>`, as its list shows it.
#[derive(Clone, PartialEq)]
struct Entry<'a> {
    place: usize,
    label: &'a str,
}

impl std::fmt::Display for Entry<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.label)
    }
}

/// What to type into a field that asks for a set form, when the form gives no example.
fn shape(input: &str) -> &'static str {
    match input {
        "date" => "YYYY-MM-DD",
        "time" => "HH:MM",
        "datetime-local" => "YYYY-MM-DDTHH:MM",
        "month" => "YYYY-MM",
        "week" => "YYYY-Www",
        "color" => "#rrggbb",
        _ => "",
    }
}

fn is_control(element: &ElementRef<'_>) -> bool {
    CONTROLS.contains(&element.value().name())
}

fn has_control(element: ElementRef<'_>) -> bool {
    element.descendent_elements().any(|inside| is_control(&inside))
}

/// The nearest element around `element` called `tag`.
fn closest<'a>(element: ElementRef<'a>, tag: &str) -> Option<ElementRef<'a>> {
    element
        .ancestors()
        .filter_map(ElementRef::wrap)
        .find(|around| around.value().name() == tag)
}

/// The words of `element` without the controls in it, as a label reads.
fn words(element: ElementRef<'_>) -> String {
    let mut text = String::new();
    gather(element, &mut text, 0);
    tidy(&text)
}

fn gather(element: ElementRef<'_>, into: &mut String, depth: usize) {
    if depth >= MAX_DOM_DEPTH {
        return;
    }
    for child in element.children() {
        let Some(inner) = ElementRef::wrap(child) else {
            if let Node::Text(text) = child.value() {
                into.extend(text.chars().map(space));
            }
            continue;
        };
        match inner.value().name() {
            "br" => into.push('\n'),
            "img" => into.push_str(inner.attr("alt").unwrap_or_default()),
            tag if UNSEEN.contains(&tag) || CONTROLS.contains(&tag) || tag == "svg" => {}
            tag => {
                if BLOCKS.contains(&tag) || HEADINGS.contains(&tag) {
                    into.push(' ');
                }
                gather(inner, into, depth + 1);
            }
        }
    }
}

/// A space in HTML: the ones it folds into one.
fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0c')
}

fn space(c: char) -> char {
    if is_space(c) { ' ' } else { c }
}

/// `text` with each run of spaces made one, and none at the ends of its lines. Its line breaks
/// came from `<br>`.
fn tidy(text: &str) -> String {
    let lines: Vec<String> = text
        .split('\n')
        .map(|line| {
            line.split(' ')
                .filter(|word| !word.is_empty())
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect();
    lines.join("\n").trim_matches('\n').to_owned()
}

/// `text` on one line, its spaces made single.
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A field's name as words: `first_name` is "first name".
fn readable(name: &str) -> String {
    name.split(['_', '-'])
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Whether an answer is called "Other", as OMP decides it: the word "other", in any case, at its start.
fn is_other(label: &str) -> bool {
    label
        .trim_start_matches(js_space)
        .split_at_checked(5)
        .is_some_and(|(word, rest)| {
            word.eq_ignore_ascii_case("other") && !rest.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
        })
}

/// A space as the agent's JavaScript sees one.
fn js_space(c: char) -> bool {
    (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}'
}

fn js_trim(text: &str) -> &str {
    text.trim_matches(js_space)
}

/// Whether an answer says nothing: a text of spaces is empty.
fn blank(text: &str) -> bool {
    js_trim(text).is_empty()
}

/// The number written in `text`, if it is a finite one.
fn number(text: &str) -> Option<f64> {
    js_trim(text).parse::<f64>().ok().filter(|n| n.is_finite())
}

/// A number as JSON. Whole numbers are written without a decimal point.
fn json_number(n: f64) -> Value {
    if n.fract() == 0.0 && n.abs() < 9_007_199_254_740_992.0 {
        Value::from(n as i64)
    } else {
        serde_json::Number::from_f64(n).map_or(Value::Null, Value::Number)
    }
}

/// Whether `text` is an email address, by the agent's own rule: one `@`, words on both sides,
/// no spaces.
fn is_email(text: &str) -> bool {
    let mut parts = text.split('@');
    let two = matches!(
        (parts.next(), parts.next(), parts.next()),
        (Some(user), Some(host), None) if !user.is_empty() && !host.is_empty()
    );
    two && !text.chars().any(js_space)
}

/// Whether `text` is a whole address with its scheme, like `https://example.com/page`. Where
/// this could disagree with the agent's own check (a browser's URL reader) it is the stricter,
/// so that what passes here passes there.
fn is_url(text: &str) -> bool {
    let Some((scheme, rest)) = text.split_once(':') else {
        return false;
    };
    let scheme_fine = scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    if !scheme_fine || rest.is_empty() || text.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    // These schemes need a host after `//`; others may have one. A `file:` address may have
    // none, never has a user or a port, and its `//` can be written with `\`.
    let file = scheme.eq_ignore_ascii_case("file");
    let special = file
        || ["http", "https", "ws", "wss", "ftp"]
            .iter()
            .any(|name| scheme.eq_ignore_ascii_case(name));
    let slashes: &[char] = if file { &['/', '\\'] } else { &['/'] };
    let Some(rest) = rest.strip_prefix(slashes).and_then(|rest| rest.strip_prefix(slashes)) else {
        return !special || file;
    };
    let ends: &[char] = if special {
        &['/', '?', '#', '\\']
    } else {
        &['/', '?', '#']
    };
    let authority = rest.split(ends).next().unwrap_or_default();
    let place = authority.rsplit_once('@').map_or(authority, |(_, after)| after);
    let (host_fine, after) = match place.strip_prefix('[') {
        Some(inner) => match inner.split_once(']') {
            Some((address, after)) => (
                !address.is_empty() && address.chars().all(|c| c.is_ascii_hexdigit() || matches!(c, ':' | '.')),
                after,
            ),
            None => (false, ""),
        },
        None => {
            let (host, after) = place.split_at(place.find(':').unwrap_or(place.len()));
            (is_host(host, special), after)
        }
    };
    // A file address may name a host or a Windows drive (`file://C:/x`), never a user or a port.
    if file {
        let drive = matches!(authority.as_bytes(), [letter, b':' | b'|'] if letter.is_ascii_alphabetic());
        return authority.is_empty() || drive || (host_fine && after.is_empty() && place == authority);
    }
    let port = after.strip_prefix(':').unwrap_or(after);
    host_fine
        && (after.is_empty() || after.starts_with(':'))
        && port.chars().all(|c| c.is_ascii_digit())
        && port.parse::<u32>().map_or(port.is_empty(), |port| port <= 65535)
}

/// Whether `host` can stand between `//` and the rest of an address.
fn is_host(host: &str, special: bool) -> bool {
    if host
        .chars()
        .any(|c| "#/:<>?@[\\]^|".contains(c) || (special && c == '%'))
    {
        return false;
    }
    if !special {
        return true;
    }
    // A name whose last part is a number is read as an IPv4 address, and must then be one.
    let last = host
        .strip_suffix('.')
        .unwrap_or(host)
        .rsplit('.')
        .next()
        .unwrap_or_default();
    let numeric = !last.is_empty()
        && (last.chars().all(|c| c.is_ascii_digit()) || last.get(..2).is_some_and(|x| x.eq_ignore_ascii_case("0x")));
    !host.is_empty() && (!numeric || is_ipv4(host))
}

/// Whether `host` is four numbers up to 255, written plainly.
fn is_ipv4(host: &str) -> bool {
    let parts: Vec<&str> = host.strip_suffix('.').unwrap_or(host).split('.').collect();
    parts.len() == 4
        && parts.iter().all(|part| {
            !part.is_empty()
                && (*part == "0" || !part.starts_with('0'))
                && part.chars().all(|c| c.is_ascii_digit())
                && part.parse::<u16>().is_ok_and(|n| n <= 255)
        })
}

/// `html` with its character references made the ones OMP's own reader decodes: a number, or a
/// name in its short table, each ended by `;`. Every other `&` is written `&amp;`, so that the
/// browser's reader used here keeps it as it stands, as OMP does: `&le;` stays `&le;`, where a
/// browser reads `≤`. An answer's value is then the one OMP offered.
fn omp_references(html: &str) -> String {
    static REFERENCE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new("&(?:#([xX][0-9a-fA-F]+|[0-9]+);|([A-Za-z][A-Za-z0-9]+);)?").expect("the pattern is valid")
    });
    REFERENCE
        .replace_all(html, |reference: &regex::Captures<'_>| {
            let decoded = match (reference.get(1), reference.get(2)) {
                (Some(number), _) => Some(omp_number(number.as_str())),
                // By its case, else in small letters.
                (None, Some(name)) => {
                    omp_entity(name.as_str()).or_else(|| omp_entity(&name.as_str().to_ascii_lowercase()))
                }
                (None, None) => None,
            };
            match decoded {
                // The browser's reader takes these numbers for other characters.
                Some(c @ '\u{80}'..='\u{9f}') => c.to_string(),
                Some(c) => format!("&#x{:x};", u32::from(c)),
                None => format!("&amp;{}", &reference[0][1..]),
            }
        })
        .into_owned()
}

/// The character OMP reads for the number in a reference: `x41` and `65` are `A`. A number that
/// is no character is `�`.
fn omp_number(number: &str) -> char {
    let code = match number.strip_prefix(['x', 'X']) {
        Some(hex) => u32::from_str_radix(hex, 16),
        None => number.parse(),
    };
    code.ok()
        .filter(|code| *code > 0)
        .and_then(char::from_u32)
        .unwrap_or('\u{fffd}')
}

/// The character of a named reference in OMP's table, the only names it decodes.
fn omp_entity(name: &str) -> Option<char> {
    let c = match name {
        "AElig" => 'Æ',
        "Aacute" => 'Á',
        "Acirc" => 'Â',
        "Agrave" => 'À',
        "Aring" => 'Å',
        "Atilde" => 'Ã',
        "Auml" => 'Ä',
        "Ccedil" => 'Ç',
        "ETH" => 'Ð',
        "Eacute" => 'É',
        "Ecirc" => 'Ê',
        "Egrave" => 'È',
        "Euml" => 'Ë',
        "Iacute" => 'Í',
        "Icirc" => 'Î',
        "Igrave" => 'Ì',
        "Iuml" => 'Ï',
        "Ntilde" => 'Ñ',
        "Oacute" => 'Ó',
        "Ocirc" => 'Ô',
        "Ograve" => 'Ò',
        "Oslash" => 'Ø',
        "Otilde" => 'Õ',
        "Ouml" => 'Ö',
        "THORN" => 'Þ',
        "Uacute" => 'Ú',
        "Ucirc" => 'Û',
        "Ugrave" => 'Ù',
        "Uuml" => 'Ü',
        "Yacute" => 'Ý',
        "aacute" => 'á',
        "acirc" => 'â',
        "aelig" => 'æ',
        "agrave" => 'à',
        "aring" => 'å',
        "atilde" => 'ã',
        "auml" => 'ä',
        "amp" => '&',
        "apos" => '\'',
        "bull" => '•',
        "brvbar" => '¦',
        "ccedil" => 'ç',
        "cedil" => '¸',
        "cent" => '¢',
        "copy" => '©',
        "deg" => '°',
        "curren" => '¤',
        "divide" => '÷',
        "emsp" => '\u{2003}',
        "ensp" => '\u{2002}',
        "euro" => '€',
        "eacute" => 'é',
        "ecirc" => 'ê',
        "egrave" => 'è',
        "eth" => 'ð',
        "euml" => 'ë',
        "frac12" => '½',
        "frac14" => '¼',
        "frac34" => '¾',
        "gt" => '>',
        "iacute" => 'í',
        "icirc" => 'î',
        "iexcl" => '¡',
        "igrave" => 'ì',
        "iquest" => '¿',
        "iuml" => 'ï',
        "hellip" => '…',
        "laquo" => '«',
        "ldquo" => '“',
        "lsquo" => '‘',
        "lt" => '<',
        "mdash" => '—',
        "macr" => '¯',
        "micro" => 'µ',
        "middot" => '·',
        "nbsp" => '\u{a0}',
        "ndash" => '–',
        "ntilde" => 'ñ',
        "oacute" => 'ó',
        "ocirc" => 'ô',
        "ograve" => 'ò',
        "ordf" => 'ª',
        "ordm" => 'º',
        "oslash" => 'ø',
        "otilde" => 'õ',
        "ouml" => 'ö',
        "para" => '¶',
        "pound" => '£',
        "plusmn" => '±',
        "quot" => '"',
        "raquo" => '»',
        "rdquo" => '”',
        "reg" => '®',
        "rsquo" => '’',
        "sect" => '§',
        "shy" => '\u{ad}',
        "szlig" => 'ß',
        "thorn" => 'þ',
        "sup1" => '¹',
        "sup2" => '²',
        "sup3" => '³',
        "thinsp" => '\u{2009}',
        "times" => '×',
        "trade" => '™',
        "uacute" => 'ú',
        "ucirc" => 'û',
        "ugrave" => 'ù',
        "uml" => '¨',
        "uuml" => 'ü',
        "yacute" => 'ý',
        "yuml" => 'ÿ',
        "yen" => '¥',
        _ => return None,
    };
    Some(c)
}

/// `pattern`, which the agent's JavaScript reads, written for the regex crate. There `\d`, `\w`
/// and `\b` count the digits and letters of every script; in JavaScript only the ASCII ones.
/// JavaScript's `\s` takes its own spaces, and `[\b]` is a backspace. Nothing when the agent
/// cannot compile the pattern: it then checks no answer against it.
fn js_pattern(pattern: &str) -> Option<String> {
    if pattern.len() > MAX_PATTERN_BYTES || !javascript_reads(pattern) {
        return None;
    }
    let mut written = String::with_capacity(pattern.len());
    // How many `[…]` are open here.
    let mut classes = 0_usize;
    let mut chars = pattern.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                let Some(escaped) = chars.next() else {
                    written.push(c);
                    break;
                };
                let set = match escaped.to_ascii_lowercase() {
                    'd' => Some("0-9"),
                    'w' => Some("0-9A-Za-z_"),
                    's' => Some(JS_SPACES),
                    _ => None,
                };
                match (set, escaped) {
                    // `\D`, `\W` and `\S` are all but the set.
                    (Some(set), _) => {
                        let not = if escaped.is_ascii_uppercase() { "^" } else { "" };
                        written.push_str(&format!("[{not}{set}]"));
                    }
                    (None, 'b' | 'B') if classes == 0 => written.push_str(&format!(r"(?-u:\{escaped})")),
                    (None, 'b') => written.push_str(r"\x08"),
                    (None, _) => {
                        written.push(c);
                        written.push(escaped);
                    }
                }
            }
            '[' => {
                classes += 1;
                written.push(c);
                // In `[[:alpha:]]` the regex crate reads the letters, JavaScript five characters.
                if chars.as_str().starts_with(':') {
                    chars.next();
                    written.push_str(r"\:");
                }
            }
            ']' if classes > 0 => {
                classes -= 1;
                written.push(c);
            }
            _ => written.push(c),
        }
    }
    Some(written)
}

/// Whether the agent's JavaScript compiles `pattern`, which OMP reads as `^(?:pattern)$` with
/// the `v` flag. That flag is strict: in `[…]` a `-` must make a range, and `(`, `)`, `{`, `}`,
/// `/`, `|` and doubled punctuation such as `..` must be escaped, so `[\w.-]+` is no pattern to
/// it. Outside `[…]`, `{`, `}` and `]` must be escaped, and only punctuation that means
/// something may be. Lookaround, backreferences, `\q{…}` and surrogates, which the regex crate
/// cannot read either, are counted out. So are Unicode properties other than the general
/// categories by their short names: JavaScript takes only exact spellings, not checked here.
/// A `--` or `&&` in a `[…]` inside another is counted out too: the agent's engine refuses
/// some of those that others take. Past `NESTED` groups and sets it is counted out without
/// reading, so that reading it never runs out of stack; the regex crate refuses those anyway.
fn javascript_reads(pattern: &str) -> bool {
    if pattern.chars().filter(|c| matches!(c, '(' | '[')).count() > NESTED || nested_set_operation(pattern) {
        return false;
    }
    let chars: Vec<char> = format!("^(?:{pattern})$").chars().collect();
    let mut reader = Pattern { chars: &chars, at: 0 };
    reader.alternatives() && reader.at == chars.len()
}

/// How many groups and sets a pattern may open before it is counted out unread.
const NESTED: usize = 250;

/// Whether a `[…]` inside another holds `--` or `&&`.
fn nested_set_operation(pattern: &str) -> bool {
    let (mut depth, mut escaped, mut last) = (0_usize, false, None);
    for c in pattern.chars() {
        if escaped {
            (escaped, last) = (false, None);
            continue;
        }
        match c {
            '\\' => escaped = true,
            '[' => depth += 1,
            ']' if depth > 0 => depth -= 1,
            '-' | '&' if depth >= 2 && last == Some(c) => return true,
            _ => {}
        }
        last = Some(c);
    }
    false
}

/// A JavaScript pattern with the `v` flag, read one character at a time. Each method reads one
/// part of it and says whether that part is written right.
struct Pattern<'a> {
    chars: &'a [char],
    at: usize,
}

/// One member of `[…]`: a character, which can start or end a range, or a set of them.
enum Member {
    Char(char),
    Set,
}

impl Pattern<'_> {
    fn peek(&self, ahead: usize) -> Option<char> {
        self.chars.get(self.at + ahead).copied()
    }

    /// Steps past `c` when it comes next.
    fn eat(&mut self, c: char) -> bool {
        let next = self.peek(0) == Some(c);
        self.at += usize::from(next);
        next
    }

    /// Alternatives split by `|`, up to a `)` or the end.
    fn alternatives(&mut self) -> bool {
        loop {
            while !matches!(self.peek(0), None | Some('|' | ')')) {
                let Some(repeatable) = self.term() else {
                    return false;
                };
                if matches!(self.peek(0), Some('*' | '+' | '?' | '{')) && !(repeatable && self.quantifier()) {
                    return false;
                }
            }
            if !self.eat('|') {
                return true;
            }
        }
    }

    /// One assertion or atom: whether it can be repeated, or nothing when it is written wrong.
    fn term(&mut self) -> Option<bool> {
        let c = self.peek(0)?;
        self.at += 1;
        match c {
            '^' | '$' => Some(false),
            '\\' if matches!(self.peek(0), Some('b' | 'B')) => {
                self.at += 1;
                Some(false)
            }
            '\\' => self.escape(false).map(|_| true),
            '(' => self.group().then_some(true),
            '[' => self.class().then_some(true),
            '*' | '+' | '?' | '{' | '}' | ']' => None,
            _ => Some(true),
        }
    }

    /// `*`, `+`, `?`, `{n}`, `{n,}` or `{n,m}`, each maybe followed by `?`.
    fn quantifier(&mut self) -> bool {
        if self.eat('{') {
            let Some(least) = self.number() else {
                return false;
            };
            let most = if self.eat(',') { self.number() } else { Some(least) };
            if !self.eat('}') || most.is_some_and(|most| most < least) {
                return false;
            }
        } else {
            self.at += 1;
        }
        self.eat('?');
        true
    }

    fn number(&mut self) -> Option<u64> {
        let mut number = None;
        while let Some(digit) = self.peek(0).and_then(|c| c.to_digit(10)) {
            self.at += 1;
            number = Some(
                number
                    .unwrap_or(0_u64)
                    .saturating_mul(10)
                    .saturating_add(u64::from(digit)),
            );
        }
        number
    }

    /// The rest of `(…)`, `(?:…)`, `(?<name>…)` or `(?i-m:…)`.
    fn group(&mut self) -> bool {
        if self.eat('?') {
            let head = if self.peek(0) == Some('<') && !matches!(self.peek(1), Some('=' | '!')) {
                self.at += 1;
                self.group_name()
            } else {
                self.modifiers()
            };
            if !head {
                return false;
            }
        }
        self.alternatives() && self.eat(')')
    }

    /// A group's name and its `>`.
    fn group_name(&mut self) -> bool {
        let start = self.at;
        while self
            .peek(0)
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
        {
            self.at += 1;
        }
        self.at > start && !self.chars[start].is_ascii_digit() && self.eat('>')
    }

    /// The flags turned on and off up to the `:`, each named at most once.
    fn modifiers(&mut self) -> bool {
        let start = self.at;
        let mut off = false;
        loop {
            let Some(c) = self.peek(0) else {
                return false;
            };
            self.at += 1;
            match c {
                // `(?-:` turns nothing off.
                ':' => return !off || self.at - start > 2,
                '-' if !off => off = true,
                'i' | 'm' | 's' if !self.chars[start..self.at - 1].contains(&c) => {}
                _ => return false,
            }
        }
    }

    /// The rest of `[…]`: members in a row, where two characters with a `-` between make a
    /// range, or single members joined by `&&` or by `--`.
    fn class(&mut self) -> bool {
        self.eat('^');
        if self.eat(']') {
            return true;
        }
        let Some(first) = self.member() else {
            return false;
        };
        for operator in ['&', '-'] {
            if self.peek(0) == Some(operator) && self.peek(1) == Some(operator) {
                while self.peek(0) == Some(operator) && self.peek(1) == Some(operator) {
                    self.at += 2;
                    if self.peek(0) == Some(operator) || self.member().is_none() {
                        return false;
                    }
                }
                return self.eat(']');
            }
        }
        // The member before, while a `-` may still make it the start of a range.
        let mut last = Some(first);
        loop {
            if self.eat(']') {
                return true;
            }
            if self.eat('-') {
                let Some(Member::Char(from)) = last.take() else {
                    return false;
                };
                if !matches!(self.member(), Some(Member::Char(to)) if from <= to) {
                    return false;
                }
            } else {
                last = self.member();
                if last.is_none() {
                    return false;
                }
            }
        }
    }

    /// One member of `[…]`: a character, a set such as `\d`, or a `[…]` inside.
    fn member(&mut self) -> Option<Member> {
        let c = self.peek(0)?;
        self.at += 1;
        match c {
            '[' => self.class().then_some(Member::Set),
            '\\' => self.escape(true),
            '(' | ')' | ']' | '{' | '}' | '/' | '-' | '|' => None,
            // Two of these in a row are kept for later syntax.
            _ if self.peek(0) == Some(c) && "&!#$%*+,.:;<=>?@^`~".contains(c) => None,
            _ => Some(Member::Char(c)),
        }
    }

    /// The rest of an escape after `\`, in `[…]` or outside it.
    fn escape(&mut self, class: bool) -> Option<Member> {
        let c = self.peek(0)?;
        self.at += 1;
        let written = match c {
            'd' | 'D' | 's' | 'S' | 'w' | 'W' => return Some(Member::Set),
            'p' | 'P' => return self.property().then_some(Member::Set),
            'f' => '\u{c}',
            'n' => '\n',
            'r' => '\r',
            't' => '\t',
            'v' => '\u{b}',
            'b' if class => '\u{8}',
            'c' => {
                let letter = self.peek(0).filter(char::is_ascii_alphabetic)?;
                self.at += 1;
                char::from(letter as u8 % 32)
            }
            '0' if !self.peek(0).is_some_and(|c| c.is_ascii_digit()) => '\0',
            'x' => self.hex(Some(2))?,
            'u' if self.eat('{') => self.hex(None)?,
            'u' => self.hex(Some(4))?,
            '^' | '$' | '\\' | '.' | '*' | '+' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '|' | '/' => c,
            '&' | '-' | '!' | '#' | '%' | ',' | ':' | ';' | '<' | '=' | '>' | '@' | '`' | '~' if class => c,
            _ => return None,
        };
        Some(Member::Char(written))
    }

    /// The character a number in hexadecimal stands for: `count` digits, or up to a `}` when
    /// there is no count.
    fn hex(&mut self, count: Option<usize>) -> Option<char> {
        let start = self.at;
        let mut value = 0_u32;
        while let Some(digit) = self.peek(0).and_then(|c| c.to_digit(16)) {
            if count == Some(self.at - start) {
                break;
            }
            self.at += 1;
            value = value.saturating_mul(16).saturating_add(digit);
        }
        let read = self.at - start;
        let whole = match count {
            Some(count) => read == count,
            None => read > 0 && self.eat('}'),
        };
        whole.then(|| char::from_u32(value)).flatten()
    }

    /// The rest of `\p{…}`: the short name of a general category, maybe after `gc=` or
    /// `General_Category=`.
    fn property(&mut self) -> bool {
        if !self.eat('{') {
            return false;
        }
        let start = self.at;
        while self.peek(0).is_some_and(|c| c != '}') {
            self.at += 1;
        }
        let name = &self.chars[start..self.at];
        const CATEGORIES: &str = "C Cc Cf Cn Co Cs L LC Ll Lm Lo Lt Lu M Mc Me Mn N Nd Nl No P Pc Pd Pe Pf Pi Po Ps \
                                  S Sc Sk Sm So Z Zl Zp Zs";
        let category = |prefix: &str| {
            CATEGORIES
                .split(' ')
                .any(|category| name.iter().copied().eq(prefix.chars().chain(category.chars())))
        };
        self.eat('}') && ["", "gc=", "General_Category="].into_iter().any(category)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::json;

    use super::*;

    /// The question from a live run.
    const COLOUR: &str = r#"<form>
<fieldset>
<legend>Which colour do you prefer?</legend>
<label><input type="radio" name="colour" value="red"> Red</label>
<label><input type="radio" name="colour" value="blue"> Blue</label>
</fieldset>
</form>"#;

    /// What `submit` sends, as one JSON value so that it compares with `json!`.
    fn sent(form: &Form, answers: &mut Answers) -> Option<Value> {
        answers.submit(form).map(Value::Object)
    }

    #[test]
    fn the_colour_is_sent_by_the_name_of_its_radios() {
        let form = Form::parse(COLOUR);
        let mut answers = Answers::new(&form);
        answers.apply(Change::Pick(0, 1));
        assert_eq!(sent(&form, &mut answers), Some(json!({ "colour": "blue" })));
    }

    #[test]
    fn each_kind_of_field_sends_its_own_shape() {
        let form = Form::parse(
            r#"<form>
<p>Set up the new service.</p>
<fieldset><legend>Which database?</legend>
<label><input type="radio" name="db" value="postgres" checked> Postgres</label>
<label><input type="radio" name="db" value="sqlite"> SQLite</label>
</fieldset>
<fieldset><legend>Which features?</legend>
<label><input type="checkbox" name="features" value="auth"> Auth</label>
<label><input type="checkbox" name="features" value="billing" checked> Billing</label>
<label><input type="checkbox" name="features" value="search"> Search</label>
</fieldset>
<label><input type="checkbox" name="agree"> I agree</label>
<label>Region <select name="region">
<option value="eu">Europe</option><option value="us" selected>America</option>
</select></label>
<label>Workers <input type="number" name="workers" min="1" max="16" value="4"></label>
<label>Service name <input type="text" name="service" required pattern="[a-z]+"></label>
<label>Notes <textarea name="notes">Keep it small</textarea></label>
<input type="hidden" name="run" value="42">
</form>"#,
        );
        let mut answers = Answers::new(&form);
        // The service name is required and still empty.
        assert_eq!(sent(&form, &mut answers), None);
        for change in [
            Change::Pick(0, 1),
            Change::Toggle(1, 0, true),
            Change::Toggle(1, 1, false),
            Change::Toggle(2, 0, true),
            Change::Pick(3, 0),
            Change::Line(4, "8".to_owned()),
            Change::Line(5, "billing".to_owned()),
            Change::Area(6, text_editor::Action::SelectAll),
            Change::Area(
                6,
                text_editor::Action::Edit(text_editor::Edit::Paste(Arc::new("Keep it tiny".to_owned()))),
            ),
        ] {
            answers.apply(change);
        }
        assert_eq!(
            sent(&form, &mut answers),
            Some(json!({
                "db": "sqlite",
                "features": ["auth"],
                "agree": "on",
                "region": "eu",
                "workers": 8,
                "service": "billing",
                "notes": "Keep it tiny",
                "run": "42",
            }))
        );
    }

    #[test]
    fn other_is_the_value_of_radios_and_one_more_entry_of_checkboxes() {
        let form = Form::parse(
            r#"<form>
<p>Which colour?</p>
<label><input type="radio" name="colour" value="red"> Red</label>
<label><input type="radio" name="colour" value="blue"> Blue</label>
<p>Which sizes?</p>
<label><input type="checkbox" name="size" value="s"> Small</label>
<label><input type="checkbox" name="size" value="l"> Large</label>
</form>"#,
        );
        let mut answers = Answers::new(&form);
        answers.apply(Change::Pick(0, 0));
        answers.apply(Change::Other(0, " Green ".to_owned()));
        answers.apply(Change::Toggle(1, 1, true));
        answers.apply(Change::Other(1, "Huge".to_owned()));
        assert_eq!(
            sent(&form, &mut answers),
            Some(json!({ "colour": "Green", "size": ["l", "Huge"] }))
        );
        // Words that are the value of an answer are that answer, sent once.
        answers.apply(Change::Other(1, "l".to_owned()));
        assert_eq!(
            sent(&form, &mut answers),
            Some(json!({ "colour": "Green", "size": ["l"] }))
        );
    }

    #[test]
    fn other_is_not_offered_beside_an_answer_called_other() {
        let form = Form::parse(
            r#"<form>
<p>Which pet?</p>
<label><input type="radio" name="pet" value="cat"> Cat</label>
<label><input type="radio" name="pet" value="other"> Other</label>
</form>"#,
        );
        let mut answers = Answers::new(&form);
        answers.apply(Change::Other(0, "Dog".to_owned()));
        assert_eq!(sent(&form, &mut answers), Some(json!({})));
        answers.apply(Change::Pick(0, 1));
        assert_eq!(sent(&form, &mut answers), Some(json!({ "pet": "other" })));
    }

    #[test]
    fn an_answer_that_breaks_a_rule_is_held_back() {
        let form = Form::parse(
            r#"<form>
<fieldset><legend>Which plan?</legend>
<label><input type="radio" name="plan" value="free" required> Free</label>
<label><input type="radio" name="plan" value="pro"> Pro</label>
</fieldset>
<label>Seats <input type="number" name="seats" max="10"></label>
<label>Code <input type="text" name="code" pattern="[A-Z]{3}"></label>
<label>Reason <input type="text" name="reason" required></label>
</form>"#,
        );
        let mut answers = Answers::new(&form);
        for change in [
            Change::Line(1, "8".to_owned()),
            Change::Line(2, "ABC".to_owned()),
            Change::Line(3, "because".to_owned()),
        ] {
            answers.apply(change);
        }
        // No plan is picked yet.
        assert_eq!(sent(&form, &mut answers), None);
        answers.apply(Change::Pick(0, 1));
        let fine = Some(json!({ "plan": "pro", "seats": 8, "code": "ABC", "reason": "because" }));
        assert_eq!(sent(&form, &mut answers), fine);
        for (broken, fixed) in [
            (Change::Line(1, "12".to_owned()), Change::Line(1, "10".to_owned())),
            (Change::Line(2, "ab1".to_owned()), Change::Line(2, "ABC".to_owned())),
            (Change::Line(3, "   ".to_owned()), Change::Line(3, "because".to_owned())),
        ] {
            answers.apply(broken.clone());
            assert_eq!(sent(&form, &mut answers), None, "{broken:?} was let through");
            answers.apply(fixed);
            assert!(sent(&form, &mut answers).is_some());
        }
        let fixed = json!({ "plan": "pro", "seats": 10, "code": "ABC", "reason": "because" });
        assert_eq!(sent(&form, &mut answers), Some(fixed));
    }

    #[test]
    fn each_rule_on_a_typed_answer_holds_back_only_what_breaks_it() {
        let form = Form::parse(
            r#"<form>
<label>Year <input name="year" pattern="[0-9]{4}" title="Four digits."></label>
<label>Copies <input type="number" name="copies" min="2"></label>
<label>Code <input name="code" minlength="2" maxlength="3"></label>
<label>Mail <input type="email" name="mail"></label>
<label>Site <input type="url" name="site"></label>
</form>"#,
        );
        // The code is three characters as the agent counts them: an emoji is two.
        let fine = ["2026", "2", "a😀", "me@example.com", "https://example.com"];
        let mut answers = Answers::new(&form);
        for (at, text) in fine.iter().enumerate() {
            answers.apply(Change::Line(at, (*text).to_owned()));
        }
        let sent_fine = json!({
            "year": "2026", "copies": 2, "code": "a😀", "mail": "me@example.com", "site": "https://example.com",
        });
        assert_eq!(sent(&form, &mut answers), Some(sent_fine.clone()));
        for (at, broken, why) in [
            // The whole answer must match the pattern, not a part of it.
            (0, "12345", "Four digits."),
            (0, "x2026", "Four digits."),
            (1, "1", "At least 2."),
            (2, "a", "Write at least 2 characters."),
            (2, "ab😀", "Write at most 3 characters."),
            (3, "me.example.com", "Write an email address, like name@example.com."),
            (4, "example.com", "Write a whole address, like https://example.com."),
        ] {
            answers.apply(Change::Line(at, broken.to_owned()));
            assert_eq!(sent(&form, &mut answers), None, "{broken:?} was let through");
            assert_eq!(answers.problems[at].as_deref(), Some(why));
            answers.apply(Change::Line(at, fine[at].to_owned()));
            assert_eq!(sent(&form, &mut answers), Some(sent_fine.clone()));
        }
        // One emoji is two characters to the agent: long enough.
        answers.apply(Change::Line(2, "😀".to_owned()));
        assert!(sent(&form, &mut answers).is_some());
    }

    /// Whether `text` is sent as the answer to a field whose pattern is `pattern`.
    fn passes(pattern: &str, text: &str) -> bool {
        let form = Form::parse(&format!(r#"<input name="x" pattern="{pattern}">"#));
        let mut answers = Answers::new(&form);
        answers.apply(Change::Line(0, text.to_owned()));
        answers.submit(&form).is_some()
    }

    #[test]
    fn a_pattern_is_matched_as_the_agents_javascript_matches_it() {
        // What the agent's JavaScript says of each, with the `v` flag OMP gives it.
        for (pattern, text, javascript) in [
            (r"\w+", "café", false),
            (r"\w+", "naïve_name", false),
            (r"\w+", "cafe_1", true),
            (r"\d{3}", "１２３", false),
            (r"\d{3}", "١٢٣", false),
            (r"\d{3}", "123", true),
            (r"[\w.]+", "José.Pérez", false),
            (r"[\w.]+", "Jose.Perez", true),
            (r"\W", "é", true),
            (r"[^\w]", "é", true),
            (r"\D", "٣", true),
            (r"a\sb", "a\u{feff}b", true),
            (r"a\sb", "a\u{85}b", false),
            (r"a\Sb", "a\u{85}b", true),
            (r"é\bx", "éx", true),
            (r"a\bb", "ab", false),
            (r"é\Bx", "éx", false),
            (r"[\b]", "\u{8}", true),
            (r"[\b]", "b", false),
            (r"[\w.\-]+", "José", false),
            (r"[[:alpha:]]", ":", true),
            (r"[[:alpha:]]", "b", false),
        ] {
            assert_eq!(passes(pattern, text), javascript, "{pattern} on {text:?}");
        }
    }

    #[test]
    fn a_pattern_the_agents_javascript_cannot_compile_holds_nothing_back() {
        // JavaScript compiles none of these with the `v` flag OMP gives it, and OMP then takes
        // any answer.
        for (pattern, text) in [
            (r"[\w.-]+", "José"),
            (r"[\w-]+", "café"),
            (r"[-\w]+", "١٢٣"),
            (r"[a-z0-9-]+", "Hello World!"),
            (r"[^/]+", "a/b"),
            (r"[(]", "x"),
            (r"[a..z]", "b"),
            (r"[a~~b]", "x"),
            (r"[a&&&b]", "x"),
            (r"\-\d", "x"),
            (r"\d+}", "x"),
            (r"(?i)abc", "x"),
            // The agent's engine refuses these; others take them.
            (r"[A-Z[\p{L}--\p{Lu}]]+", "1"),
            (r"[\d[b--c]]", "x"),
            (r"[[a][b&&c]]", "x"),
        ] {
            assert!(passes(pattern, text), "{pattern} on {text:?}");
        }
        // Nested past what anything compiles, it is not read, and reading it cannot overflow.
        for open in ["(", "["] {
            let deep = format!("{}a", open.repeat(100_000));
            let read = std::thread::Builder::new()
                .stack_size(256 * 1024)
                .spawn(move || passes(&deep, "anything"))
                .expect("a thread")
                .join();
            assert!(matches!(read, Ok(true)), "{open} nested deep");
        }
    }

    #[test]
    fn an_address_is_whole_only_where_a_browser_reads_one() {
        // What `URL.canParse`, the agent's own check, says of each.
        for (url, browser) in [
            ("https://example.com/page", true),
            ("http://127.0.0.1:8080", true),
            ("foo://a:99", true),
            ("mailto:me@example.com", true),
            ("file:///etc/hosts", true),
            ("file://C:/x", true),
            ("file://c|/x", true),
            ("file://localhost/etc", true),
            ("file:/etc/hosts", true),
            ("file://[::1]/x", true),
            ("example.com", false),
            ("https://", false),
            ("http://1.2.3.4.5/", false),
            ("file://host:80/", false),
            ("file://1.2.3.4.5/", false),
            ("file://a%zz/", false),
            ("file://me@host/", false),
            (r"file:\\host:80\x", false),
            ("file://[::1]:80/", false),
        ] {
            assert_eq!(is_url(url), browser, "{url}");
        }
    }

    #[test]
    fn a_value_is_read_with_only_the_references_omp_decodes() {
        let form = Form::parse(
            r#"<form>
<label>Size <select name="size"><option>&le; 10 GB</option><option>&gt; 10 GB</option></select></label>
<fieldset><legend>Next?</legend>
<label><input type="radio" name="next" value="up &rarr;" checked> Up</label>
<label><input type="radio" name="next" value="R&amp;D &AMP; &Gt; &EACUTE; &#X41;&#128;&#0; &copy 2026"> Lab</label>
</fieldset>
</form>"#,
        );
        let mut answers = Answers::new(&form);
        assert_eq!(
            sent(&form, &mut answers),
            Some(json!({ "size": "&le; 10 GB", "next": "up &rarr;" }))
        );
        answers.apply(Change::Pick(0, 1));
        answers.apply(Change::Pick(1, 1));
        assert_eq!(
            sent(&form, &mut answers),
            Some(json!({ "size": "> 10 GB", "next": "R&D & > é A\u{80}\u{fffd} &copy 2026" }))
        );
    }

    #[test]
    fn the_headline_is_the_question_on_one_line() {
        assert_eq!(Form::parse(COLOUR).headline(), "Which colour do you prefer?");
        assert_eq!(
            Form::parse("<form><p>Pick  a\n   name</p><input name=\"who\"></form>").headline(),
            "Pick a name"
        );
        assert_eq!(
            Form::parse("<form><label>Your   name <input name=\"who\"></label></form>").headline(),
            "Your name"
        );
        assert_eq!(
            Form::parse(COLOUR).lines(),
            vec![
                (0, "Which colour do you prefer?".to_owned()),
                (1, "Red".to_owned()),
                (1, "Blue".to_owned())
            ]
        );
    }

    #[test]
    fn deeply_nested_dom_does_not_overflow_the_stack() {
        let html = format!("{}<p>deep</p>{}", "<div>".repeat(25_000), "</div>".repeat(25_000));
        let parsed = std::thread::Builder::new()
            .stack_size(512 * 1024)
            .spawn(move || Form::parse(&html))
            .expect("a thread")
            .join();
        assert!(parsed.is_ok(), "25,000 nested <div>s overflowed");
    }

    #[test]
    fn oversized_or_bloated_patterns_are_safely_rejected() {
        // `\s{5000}` expands JS_SPACES 5000x; size_limit rejects it cleanly instead of allocating megabytes.
        let form = Form::parse(r#"<input name="x" pattern="\s{5000}">"#);
        let Some(Field {
            kind: Kind::Text { pattern, .. },
            ..
        }) = form.fields.first()
        else {
            panic!("expected text field");
        };
        assert!(pattern.is_none());
        assert!(passes(r"\s{5000}", "not-spaces"));

        // Raw patterns longer than MAX_PATTERN_BYTES are also rejected before compiling.
        let long = "a".repeat(MAX_PATTERN_BYTES + 1);
        assert!(js_pattern(&long).is_none());
        assert!(passes(&long, "anything"));
    }
}

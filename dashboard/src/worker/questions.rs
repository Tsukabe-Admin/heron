//! Questions an agent asks in its harness's own terms, written as the HTML form the window
//! answers (`form.rs` reads it as OMP reads it), and the window's answers to it put back in the
//! harness's terms. OMP's older list of questions, Claude Code's `AskUserQuestion`, Codex's
//! `request_user_input` and opencode's forms all go through here.

use serde_json::{Map, Value};

/// One question with answers to pick from, or words to write.
pub struct Question {
    /// What its answer is sent under.
    pub name: String,
    pub asked: String,
    pub choices: Vec<Choice>,
    /// Several answers can be ticked.
    pub multi: bool,
    /// The answer picked before anything is done, by its place.
    pub recommended: Option<usize>,
    /// Written words that are not shown as they are typed.
    pub secret: bool,
}

pub struct Choice {
    /// What it is called, and what is sent when it is picked.
    pub label: String,
    pub about: Option<String>,
}

/// The form of `questions`, as OMP writes one: a fieldset each, its question as the legend,
/// then its answers (radios, or checkboxes when several can be ticked; the window adds a typed
/// "Other" to two or more), or a field to write in when it has none.
pub fn form(questions: &[Question]) -> String {
    let mut form = String::from("<form>");
    for question in questions {
        let name = escape(&question.name);
        let kind = if question.multi { "checkbox" } else { "radio" };
        let mut answers = String::new();
        for (place, choice) in question.choices.iter().enumerate() {
            let label = escape(&choice.label);
            let about = choice
                .about
                .as_deref()
                .map(|about| format!(" — {}", escape(about)))
                .unwrap_or_default();
            let checked = if question.recommended == Some(place) {
                " checked"
            } else {
                ""
            };
            answers.push_str(&format!(
                r#"<label><input type="{kind}" name="{name}" value="{label}"{checked}> {label}{about}</label>"#
            ));
        }
        if answers.is_empty() {
            answers = match question.secret {
                true => format!(r#"<input type="password" name="{name}">"#),
                false => format!(r#"<textarea name="{name}"></textarea>"#),
            };
        }
        form.push_str(&format!(
            "<fieldset><legend>{}</legend>{answers}</fieldset>",
            escape(&question.asked)
        ));
    }
    form.push_str("</form>");
    form
}

/// `text` with the characters that mean something in HTML written as entities, as OMP's
/// runtime (Bun) writes them.
pub fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#x27;"),
            c => escaped.push(c),
        }
    }
    escaped
}

/// `[{label, description}]`, as Claude Code and Codex list the answers to a question.
fn choices(options: &Value) -> Vec<Choice> {
    let options = options.as_array().into_iter().flatten();
    options
        .filter_map(|option| {
            Some(Choice {
                label: option["label"].as_str()?.to_owned(),
                about: option["description"]
                    .as_str()
                    .filter(|about| !about.trim().is_empty())
                    .map(str::to_owned),
            })
        })
        .collect()
}

/// One answer as the words it was picked or written as: a label, the labels ticked joined by
/// ", ", or what was typed. `None` when nothing was.
fn words(answer: Option<&Value>) -> Option<String> {
    let words = match answer? {
        Value::String(words) => words.clone(),
        Value::Array(items) => items.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", "),
        _ => return None,
    };
    (!words.trim().is_empty()).then_some(words)
}

/// The form of Claude Code's `AskUserQuestion`: `questions[] {question, header, options
/// [{label, description}], multiSelect}`. The questions are named `q1`, `q2`, ….
pub fn claude_form(questions: &Value) -> Option<String> {
    let questions = questions.as_array().filter(|questions| !questions.is_empty())?;
    let asked = questions.iter().enumerate().map(|(at, question)| {
        Some(Question {
            name: format!("q{}", at + 1),
            asked: question["question"].as_str()?.to_owned(),
            choices: choices(&question["options"]),
            multi: question["multiSelect"] == true,
            recommended: None,
            secret: false,
        })
    });
    Some(form(&asked.collect::<Option<Vec<_>>>()?))
}

/// The answers Claude Code takes from the form `claude_form` wrote, by the words of each
/// question: the label picked, the labels ticked joined by ", ", or the words written as "Other".
pub fn claude_answers(questions: &Value, data: &Map<String, Value>) -> Map<String, Value> {
    let questions = questions.as_array().into_iter().flatten().enumerate();
    questions
        .filter_map(|(at, question)| {
            let asked = question["question"].as_str()?;
            let answer = words(data.get(&format!("q{}", at + 1)))?;
            Some((asked.to_owned(), Value::String(answer)))
        })
        .collect()
}

/// The form of Codex's `item/tool/requestUserInput`: `questions[] {id, header, question,
/// options?, isOther, isSecret}`, each named by its id.
pub fn codex_form(questions: &Value) -> Option<String> {
    let questions = questions.as_array().filter(|questions| !questions.is_empty())?;
    let asked = questions.iter().map(|question| {
        Some(Question {
            name: question["id"].as_str()?.to_owned(),
            asked: question["question"].as_str()?.to_owned(),
            choices: choices(&question["options"]),
            multi: false,
            recommended: None,
            secret: question["isSecret"] == true,
        })
    });
    Some(form(&asked.collect::<Option<Vec<_>>>()?))
}

/// What Codex takes as the result of `item/tool/requestUserInput`: `{"answers": {id:
/// {"answers": [words]}}}`.
pub fn codex_answers(questions: &Value, data: &Map<String, Value>) -> Value {
    let questions = questions.as_array().into_iter().flatten();
    let answers: Map<String, Value> = questions
        .filter_map(|question| {
            let id = question["id"].as_str()?;
            let given: Vec<Value> = match data.get(id) {
                Some(Value::String(words)) if !words.is_empty() => vec![words.clone().into()],
                Some(Value::Array(items)) => items.clone(),
                _ => Vec::new(),
            };
            Some((id.to_owned(), serde_json::json!({ "answers": given })))
        })
        .collect();
    serde_json::json!({ "answers": answers })
}

/// The form of an opencode form (`form.created`): its title, then each field: a string with
/// options as radios when other words may be written (`custom`), else as a list; several
/// options as checkboxes, or a list that takes several; yes or no as a list; a number as a
/// field for numbers; words as a field to write in; a link as its words. A field shown only
/// for some answers (`when`) is never required: the keeper drops its answer when it does not
/// apply. Hidden fields are not shown.
pub fn opencode_form(form: &Value) -> Option<String> {
    let fields = form["fields"].as_array()?;
    let mut html = String::from("<form>");
    if let Some(title) = form["title"].as_str().filter(|title| !title.trim().is_empty()) {
        html.push_str(&format!("<legend>{}</legend>", escape(title)));
    }
    for field in fields {
        let Some(key) = field["key"].as_str() else { continue };
        if field["hidden"] == true {
            continue;
        }
        let name = escape(key);
        let title = escape(field["title"].as_str().unwrap_or(key));
        let about = field["description"]
            .as_str()
            .filter(|about| !about.trim().is_empty())
            .map(|about| format!("<p>{}</p>", escape(about)))
            .unwrap_or_default();
        let required = match field["required"] == true && field["when"].as_array().is_none_or(Vec::is_empty) {
            true => " required",
            false => "",
        };
        let default = &field["default"];
        let options: Vec<(String, String, Option<String>)> = field["options"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|option| {
                let value = option["value"].as_str()?;
                let label = option["label"].as_str().unwrap_or(value);
                let about = option["description"].as_str().filter(|about| !about.trim().is_empty());
                Some((escape(value), escape(label), about.map(escape)))
            })
            .collect();
        let picked = |value: &str| match default {
            Value::String(default) => escape(default) == value,
            Value::Array(defaults) => defaults
                .iter()
                .any(|default| default.as_str().map(escape).as_deref() == Some(value)),
            _ => false,
        };
        let list = |multiple: bool| {
            let mut list = format!(
                r#"<label>{title}<select name="{name}"{}{required}>"#,
                if multiple { " multiple" } else { "" }
            );
            if !multiple && required.is_empty() && !options.iter().any(|(value, ..)| picked(value)) {
                list.push_str(r#"<option value="">No answer</option>"#);
            }
            for (value, label, _) in &options {
                let selected = if picked(value) { " selected" } else { "" };
                list.push_str(&format!(r#"<option value="{value}"{selected}>{label}</option>"#));
            }
            list.push_str("</select></label>");
            list
        };
        let boxes = |kind: &str| {
            let mut boxes = format!("<fieldset><legend>{title}</legend>{about}");
            for (value, label, about) in &options {
                let checked = if picked(value) { " checked" } else { "" };
                let about = about.as_ref().map(|about| format!(" — {about}")).unwrap_or_default();
                boxes.push_str(&format!(
                    r#"<label><input type="{kind}" name="{name}" value="{value}"{checked}{required}> {label}{about}</label>"#
                ));
            }
            boxes.push_str("</fieldset>");
            boxes
        };
        let custom = field["custom"] == true;
        html.push_str(&match field["type"].as_str().unwrap_or_default() {
            "string" if !options.is_empty() && custom => boxes("radio"),
            "string" if !options.is_empty() => format!("{about}{}", list(false)),
            "multiselect" if custom => boxes("checkbox"),
            "multiselect" => format!("{about}{}", list(true)),
            "boolean" => {
                let (yes, no) = match default {
                    Value::Bool(true) => (" selected", ""),
                    Value::Bool(false) => ("", " selected"),
                    _ => ("", ""),
                };
                let unanswered = match (required, default) {
                    ("", Value::Null) => r#"<option value="">No answer</option>"#,
                    _ => "",
                };
                format!(
                    r#"{about}<label>{title}<select name="{name}"{required}>{unanswered}<option value="true"{yes}>Yes</option><option value="false"{no}>No</option></select></label>"#
                )
            }
            "number" | "integer" => {
                let bound = |which: &str, of: &Value| of.as_f64().map(|n| format!(r#" {which}="{n}""#)).unwrap_or_default();
                let value = default.as_f64().map(|n| format!(r#" value="{n}""#)).unwrap_or_default();
                format!(
                    r#"{about}<label>{title}<input type="number" name="{name}"{}{}{value}{required}></label>"#,
                    bound("min", &field["minimum"]),
                    bound("max", &field["maximum"])
                )
            }
            "external" => {
                let url = escape(field["url"].as_str().unwrap_or_default());
                format!("<p>{title}: {url}</p>{about}")
            }
            "string" => {
                let input = match field["format"].as_str() {
                    Some("email") => "email",
                    Some("uri") => "url",
                    _ => "text",
                };
                let mut rules = String::new();
                for (attribute, rule) in [("minlength", "minLength"), ("maxlength", "maxLength")] {
                    if let Some(n) = field[rule].as_u64() {
                        rules.push_str(&format!(r#" {attribute}="{n}""#));
                    }
                }
                for (attribute, rule) in [("pattern", "pattern"), ("placeholder", "placeholder")] {
                    if let Some(words) = field[rule].as_str() {
                        rules.push_str(&format!(r#" {attribute}="{}""#, escape(words)));
                    }
                }
                if let Some(words) = default.as_str() {
                    rules.push_str(&format!(r#" value="{}""#, escape(words)));
                }
                format!(r#"{about}<label>{title}<input type="{input}" name="{name}"{rules}{required}></label>"#)
            }
            _ => continue,
        });
    }
    html.push_str("</form>");
    Some(html)
}

/// What opencode takes as the answer to a form `opencode_form` wrote: each field's answer by its
/// key, as the field's kind wants it. Answers to fields that do not apply (`when`) are left
/// out; a hidden field sends its default. Says what is wrong when an answer breaks a rule the
/// window does not check.
pub fn opencode_answer(fields: &Value, data: &Map<String, Value>) -> Result<Map<String, Value>, String> {
    let fields: Vec<&Value> = fields.as_array().into_iter().flatten().collect();
    let mut answer = Map::new();
    for field in &fields {
        let Some(key) = field["key"].as_str() else { continue };
        let title = field["title"].as_str().unwrap_or(key);
        if field["hidden"] == true {
            if !field["default"].is_null() {
                answer.insert(key.to_owned(), field["default"].clone());
            }
            continue;
        }
        let given = data.get(key);
        let value = match field["type"].as_str().unwrap_or_default() {
            "boolean" => match given.and_then(Value::as_str) {
                Some("true") => Some(Value::Bool(true)),
                Some("false") => Some(Value::Bool(false)),
                _ => None,
            },
            kind @ ("number" | "integer") => match given {
                Some(Value::Number(n)) => {
                    let whole = n.is_i64() || n.is_u64() || n.as_f64().is_some_and(|n| n.fract() == 0.0);
                    if kind == "integer" && !whole {
                        return Err(format!("{title}: write a whole number."));
                    }
                    Some(Value::Number(n.clone()))
                }
                _ => None,
            },
            "multiselect" => {
                let picked: Vec<Value> = match given {
                    Some(Value::Array(items)) => items.clone(),
                    Some(Value::String(one)) if !one.is_empty() => vec![Value::String(one.clone())],
                    _ => Vec::new(),
                };
                let count = picked.len() as u64;
                if field["minItems"]
                    .as_u64()
                    .is_some_and(|least| count < least && count > 0)
                {
                    return Err(format!("{title}: pick at least {}.", field["minItems"]));
                }
                if field["maxItems"].as_u64().is_some_and(|most| count > most) {
                    return Err(format!("{title}: pick at most {}.", field["maxItems"]));
                }
                (!picked.is_empty()).then_some(Value::Array(picked))
            }
            "string" => given
                .and_then(Value::as_str)
                .filter(|words| !words.is_empty())
                .map(|words| Value::String(words.to_owned())),
            _ => None,
        };
        if let Some(value) = value {
            answer.insert(key.to_owned(), value);
        }
    }
    let same = |a: Option<&Value>, b: &Value| match (a, b) {
        (Some(Value::Number(a)), Value::Number(b)) => a.as_f64() == b.as_f64(),
        (a, b) => a == Some(b),
    };
    let applies = |field: &Value, answer: &Map<String, Value>| {
        let conditions = field["when"].as_array().into_iter().flatten();
        conditions.into_iter().all(|condition| {
            let given = condition["key"].as_str().and_then(|key| answer.get(key));
            match condition["op"].as_str() {
                Some("neq") => !same(given, &condition["value"]),
                _ => same(given, &condition["value"]),
            }
        })
    };
    let dropped: Vec<&str> = fields
        .iter()
        .filter(|field| !applies(field, &answer))
        .filter_map(|field| field["key"].as_str())
        .collect();
    for key in dropped {
        answer.remove(key);
    }
    Ok(answer)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::form::{Answers, Change, Form};

    /// What the window sends for `html` when the answers are changed by `changes`, as `form.rs`
    /// reads and checks it.
    fn sent(html: &str, changes: Vec<Change>) -> Option<Map<String, Value>> {
        let form = Form::parse(html);
        let mut answers = Answers::new(&form);
        for change in changes {
            answers.apply(change);
        }
        answers.submit(&form)
    }

    /// An `AskUserQuestion` from the docs: a pick, several ticked, and one answered in words.
    #[test]
    fn claude_s_questions_are_answered_by_their_words() {
        let questions = json!([
            {"question": "Which colour?", "header": "Colour", "multiSelect": false,
                "options": [{"label": "Red", "description": "warm"}, {"label": "Blue", "description": ""}]},
            {"question": "Which sizes?", "header": "Size", "multiSelect": true,
                "options": [{"label": "S", "description": ""}, {"label": "M", "description": ""}]},
            {"question": "Which shop?", "header": "Shop", "multiSelect": false,
                "options": [{"label": "North", "description": ""}, {"label": "South", "description": ""}]},
        ]);
        let html = claude_form(&questions).unwrap();
        assert!(html.contains(r#"<legend>Which colour?</legend>"#), "{html}");
        assert!(
            html.contains(r#"<input type="radio" name="q1" value="Red"> Red — warm"#),
            "{html}"
        );
        assert!(
            html.contains(r#"<input type="checkbox" name="q2" value="M"> M"#),
            "{html}"
        );
        let data = sent(
            &html,
            vec![
                Change::Pick(0, 1),
                Change::Toggle(1, 0, true),
                Change::Toggle(1, 1, true),
                Change::Other(2, "West".to_owned()),
            ],
        )
        .unwrap();
        assert_eq!(
            Value::Object(claude_answers(&questions, &data)),
            json!({"Which colour?": "Blue", "Which sizes?": "S, M", "Which shop?": "West"})
        );
    }

    #[test]
    fn codex_s_questions_are_answered_by_their_ids() {
        let questions = json!([
            {"id": "env", "header": "Env", "question": "Which environment?", "isOther": true, "isSecret": false,
                "options": [{"label": "staging", "description": "safe"}, {"label": "prod", "description": "live"}]},
            {"id": "token", "header": "Token", "question": "Your token?", "isOther": false, "isSecret": true},
        ]);
        let html = codex_form(&questions).unwrap();
        assert!(html.contains(r#"<input type="password" name="token">"#), "{html}");
        let data = sent(&html, vec![Change::Pick(0, 1), Change::Line(1, "s3cret".to_owned())]).unwrap();
        assert_eq!(
            codex_answers(&questions, &data),
            json!({"answers": {"env": {"answers": ["prod"]}, "token": {"answers": ["s3cret"]}}})
        );
        assert_eq!(codex_form(&json!([])), None);
    }

    /// A form of every kind of field opencode has, answered through the window and back.
    #[test]
    fn opencode_s_forms_go_both_ways() {
        let form = json!({"id": "frm_1", "sessionID": "ses_1", "title": "Set up the release", "fields": [
            {"key": "channel", "type": "string", "title": "Channel", "required": true, "custom": false,
                "options": [{"value": "beta", "label": "Beta"}, {"value": "stable", "label": "Stable"}]},
            {"key": "colour", "type": "string", "title": "Colour", "custom": true,
                "options": [{"value": "red", "label": "Red"}, {"value": "blue", "label": "Blue"}]},
            {"key": "notify", "type": "boolean", "title": "Tell the team?", "default": false},
            {"key": "count", "type": "integer", "title": "How many?", "minimum": 1, "maximum": 9},
            {"key": "targets", "type": "multiselect", "title": "Targets", "custom": false, "maxItems": 1,
                "options": [{"value": "linux", "label": "Linux"}, {"value": "mac", "label": "Mac"}]},
            {"key": "why", "type": "string", "title": "Why?", "when": [{"key": "notify", "op": "eq", "value": true}]},
            {"key": "docs", "type": "external", "title": "Read first", "url": "https://example.com/r"},
            {"key": "run", "type": "string", "hidden": true, "default": "42"},
        ]});
        let html = opencode_form(&form).unwrap();
        assert!(html.starts_with("<form><legend>Set up the release</legend>"), "{html}");
        // Options that only take what they list have no "Other".
        assert!(html.contains(r#"<select name="channel" required>"#), "{html}");
        assert!(
            html.contains(r#"<input type="radio" name="colour" value="blue"> Blue"#),
            "{html}"
        );
        assert!(html.contains(r#"<option value="false" selected>No</option>"#), "{html}");
        assert!(
            html.contains(r#"<input type="number" name="count" min="1" max="9">"#),
            "{html}"
        );
        assert!(html.contains(r#"<select name="targets" multiple>"#), "{html}");
        assert!(html.contains("Read first: https://example.com/r"), "{html}");
        assert!(!html.contains("run"), "a hidden field showed: {html}");

        let fields = &form["fields"];
        let data = sent(
            &html,
            vec![
                Change::Pick(0, 1),
                Change::Other(1, "green".to_owned()),
                Change::Line(3, "3".to_owned()),
                Change::Toggle(4, 0, true),
                Change::Line(5, "they asked".to_owned()),
            ],
        )
        .unwrap();
        // "Why?" is answered, but only applies when the team is told.
        assert_eq!(
            Value::Object(opencode_answer(fields, &data).unwrap()),
            json!({"channel": "stable", "colour": "green", "notify": false, "count": 3,
                "targets": ["linux"], "run": "42"})
        );
        let mut told = data.clone();
        told.insert("notify".to_owned(), json!("true"));
        assert_eq!(opencode_answer(fields, &told).unwrap()["why"], "they asked");
        told.insert("targets".to_owned(), json!(["linux", "mac"]));
        assert_eq!(opencode_answer(fields, &told).unwrap_err(), "Targets: pick at most 1.");
        told.insert("count".to_owned(), json!(2.5));
        assert_eq!(
            opencode_answer(fields, &told).unwrap_err(),
            "How many?: write a whole number."
        );
    }
}

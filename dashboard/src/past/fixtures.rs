//! Small session files in the shapes OMP and Claude Code write, made in a folder of their own
//! for each test and taken away after it.

use std::{
    ffi::CString,
    fs,
    io::Write,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
    time::Duration,
};

use super::Places;

pub struct Fixture {
    pub root: PathBuf,
    pub places: Places,
    pub index: PathBuf,
    pub omp_main: PathBuf,
    pub omp_helper: PathBuf,
    pub claude_main: PathBuf,
    pub claude_helper: PathBuf,
}

/// OMP's first line: the title, padded so a longer title fits in the same bytes.
pub fn omp_title(title: &str) -> String {
    let line = format!(r#"{{"type":"title","v":1,"title":"{title}","source":"auto","pad":""}}"#);
    let pad = " ".repeat(160usize.saturating_sub(line.len()));
    format!(r#"{{"type":"title","v":1,"title":"{title}","source":"auto","pad":"{pad}"}}"#)
}

/// What OMP's main session holds when the test starts.
pub fn omp_main_lines() -> Vec<String> {
    vec![
        omp_title("\u{f02e9} FIX: First title"),
        r#"{"type":"session","version":3,"id":"s1","timestamp":"2026-11-23T07:00:00.000Z","cwd":"/w"}"#.into(),
        r#"{"type":"model_change","id":"a","timestamp":"2026-11-23T07:00:00.100Z","model":"anthropic/claude-opus-5-5"}"#.into(),
        r#"{"type":"message","id":"b","timestamp":"2026-11-23T07:00:01.000Z","message":{"role":"user","content":[{"type":"text","text":"Please measure the gpu dial"}],"attribution":"user"}}"#.into(),
        r#"{"type":"message","id":"c","timestamp":"2026-11-23T07:00:05.000Z","message":{"role":"assistant","content":[{"type":"thinking","thinking":"Let me look"},{"type":"toolCall","id":"t1","name":"bash","arguments":{"command":"cargo test --workspace"}},{"type":"toolCall","id":"t2","name":"task","arguments":{"tasks":[{"name":"Helper","task":"look"}]}}],"provider":"anthropic","model":"claude-opus-5-5","stopReason":"toolUse","usage":{"input":10,"output":100,"cacheRead":1000,"cacheWrite":0,"cost":{"total":0.5}},"contextSnapshot":{"promptTokens":1010}}}"#.into(),
        r#"{"type":"custom","customType":"tool_execution_start","data":{"toolCallId":"t1","toolName":"bash","startedAt":"2026-11-23T07:00:06.000Z","args":{}},"timestamp":"2026-11-23T07:00:06.000Z"}"#.into(),
        r#"{"type":"message","timestamp":"2026-11-23T07:00:09.000Z","message":{"role":"toolResult","toolCallId":"t1","toolName":"bash","content":[{"type":"text","text":"error: snapshot incus failed"}],"isError":true}}"#.into(),
        r#"{"type":"message","timestamp":"2026-11-23T07:00:10.000Z","message":{"role":"toolResult","toolCallId":"t2","toolName":"task","content":[{"type":"text","text":"started"}],"isError":false,"details":{"progress":[{"id":"Helper"}]}}}"#.into(),
        r#"{"type":"model_usage","timestamp":"2026-11-23T07:00:11.000Z","purpose":"title","provider":"anthropic","model":"claude-haiku-5-5","usage":{"input":4,"output":27,"cacheRead":0,"cacheWrite":0,"cost":{"total":0.25}}}"#.into(),
    ]
}

/// What OMP's main session writes later: a reply, and its exit.
pub fn omp_main_more() -> Vec<String> {
    vec![
        r#"{"type":"message","timestamp":"2026-11-23T08:00:00.000Z","message":{"role":"assistant","content":[{"type":"text","text":"All green now."}],"provider":"anthropic","model":"claude-opus-5-5","stopReason":"stop","usage":{"input":1,"output":10,"cacheRead":0,"cacheWrite":0,"cost":{"total":0.25}}}}"#.into(),
        r#"{"type":"custom","customType":"session_exit","data":{"reason":"dispose","kind":"normal"},"timestamp":"2026-11-23T08:00:01.000Z"}"#.into(),
    ]
}

pub fn claude_main_lines() -> Vec<String> {
    vec![
        r#"{"type":"permission-mode","permissionMode":"default","sessionId":"c1"}"#.into(),
        r#"{"type":"user","origin":{"kind":"human"},"cwd":"/w/c","sessionId":"c1","timestamp":"2026-11-23T09:00:00.000Z","message":{"role":"user","content":"Make the snapshot work"}}"#.into(),
        // One request, written once per block: the second line has the complete usage.
        r#"{"type":"assistant","cwd":"/w/c","timestamp":"2026-11-23T09:00:05.000Z","requestId":"r1","message":{"model":"claude-opus-5-5","id":"m1","content":[{"type":"thinking","thinking":"hm"}],"usage":{"input_tokens":1000000,"output_tokens":0,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}}"#.into(),
        r#"{"type":"assistant","cwd":"/w/c","timestamp":"2026-11-23T09:00:06.000Z","requestId":"r1","message":{"model":"claude-opus-5-5","id":"m1","content":[{"type":"tool_use","id":"tu1","name":"Agent","input":{"subagent_type":"Explore","description":"Look"}}],"usage":{"input_tokens":1000000,"output_tokens":1000000,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}}"#.into(),
        // The same request once more with less: it is not counted again.
        r#"{"type":"assistant","cwd":"/w/c","timestamp":"2026-11-23T09:00:06.500Z","requestId":"r1","message":{"model":"claude-opus-5-5","id":"m1","content":[{"type":"text","text":"Sent a helper."}],"usage":{"input_tokens":1000000,"output_tokens":5,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}}"#.into(),
        r#"{"type":"user","cwd":"/w/c","timestamp":"2026-11-23T09:00:20.000Z","toolUseResult":{},"message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tu1","content":"Found it"}]}}"#.into(),
        r#"{"type":"ai-title","aiTitle":"Snapshot fix","sessionId":"c1"}"#.into(),
        r#"{"type":"custom-title","customTitle":"My snapshot","sessionId":"c1"}"#.into(),
        r#"{"type":"ai-title","aiTitle":"Later AI title","sessionId":"c1"}"#.into(),
        r#"{"type":"cost-state","sessionId":"c1","totalCostUSD":40.0}"#.into(),
    ]
}

pub fn claude_helper_lines() -> Vec<String> {
    vec![
        r#"{"type":"user","isSidechain":true,"cwd":"/w/c","timestamp":"2026-11-23T09:00:07.000Z","message":{"role":"user","content":"Look around"}}"#.into(),
        r#"{"type":"assistant","isSidechain":true,"cwd":"/w/c","timestamp":"2026-11-23T09:00:08.000Z","requestId":"r2","message":{"model":"claude-haiku-4-5-20251001","id":"m2","stop_reason":"end_turn","content":[{"type":"text","text":"Found it"}],"usage":{"input_tokens":1000000,"output_tokens":0}}}"#.into(),
    ]
}

impl Fixture {
    pub fn new() -> Fixture {
        let root = heron_core::test_tmp().join(format!("heron-past-{}", heron_core::random_hex(12).unwrap()));
        let omp = root.join("omp");
        let claude = root.join("claude");
        let omp_main = omp.join("-w/2026-11-23T07-00-00-000Z_s1.jsonl");
        let omp_folder = omp.join("-w/2026-11-23T07-00-00-000Z_s1");
        let omp_helper = omp_folder.join("Helper.jsonl");
        let claude_main = claude.join("-w-c/c1.jsonl");
        let claude_helper = claude.join("-w-c/c1/subagents/agent-a1.jsonl");
        fs::create_dir_all(omp_folder.join("local")).unwrap();
        fs::create_dir_all(claude_helper.parent().unwrap()).unwrap();
        write(&omp_main, &omp_main_lines());
        let parent = omp_main.display();
        write(
            &omp_helper,
            &[
                omp_title(""),
                format!(
                    r#"{{"type":"session","version":3,"id":"h1","timestamp":"2026-11-23T07:00:10.000Z","cwd":"/w","parentSession":"{parent}"}}"#
                ),
                r#"{"type":"message","timestamp":"2026-11-23T07:00:11.000Z","message":{"role":"user","content":"Look at the dial","attribution":"agent"}}"#.into(),
                r#"{"type":"message","timestamp":"2026-11-23T07:00:12.000Z","message":{"role":"assistant","content":[{"type":"text","text":"Done"}],"provider":"deepseek","model":"deepseek-flash","stopReason":"stop","usage":{"input":100,"output":10,"cost":{"total":0.01}}}}"#.into(),
            ],
        );
        // Not sessions: the file of deeds, and spilled output.
        write(
            &omp_folder.join("changes.jsonl"),
            &[r#"{"event":"call","command":"ls"}"#.into()],
        );
        write(&omp_folder.join("local/1.log"), &["output".into()]);
        write(&claude_main, &claude_main_lines());
        write(&claude_helper, &claude_helper_lines());
        fs::write(
            claude_helper.with_extension("meta.json"),
            r#"{"agentType":"Explore","description":"Look","toolUseId":"tu1","spawnDepth":1}"#,
        )
        .unwrap();
        Fixture {
            places: Places {
                omp_sessions: Some(omp),
                claude_projects: Some(claude),
                ..Places::default()
            },
            index: root.join("cache/heron/history.db"),
            root,
            omp_main,
            omp_helper,
            claude_main,
            claude_helper,
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// Writes `lines`, each ended.
pub fn write(path: &std::path::Path, lines: &[String]) {
    let mut text = lines.join("\n");
    text.push('\n');
    fs::write(path, text).unwrap();
}

/// Adds `text` to the end of `path`, as an agent writing does.
pub fn append(path: &std::path::Path, text: &str) {
    fs::OpenOptions::new()
        .append(true)
        .open(path)
        .unwrap()
        .write_all(text.as_bytes())
        .unwrap();
}

/// Makes a pipe at `path`: opened to be read, it waits for a writer that never comes.
pub fn pipe(path: &Path) {
    let name = CString::new(path.as_os_str().as_bytes()).unwrap();
    // SAFETY: mkfifo reads the path it is given, a string that ends in a nul byte.
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
}

/// What `work` ends in, which it must end in within ten seconds: a read that waits on a pipe
/// never would, and the test fails instead of waiting with it.
pub fn soon<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    let (send, got) = mpsc::channel();
    thread::spawn(move || {
        let _ = send.send(work());
    });
    got.recv_timeout(Duration::from_secs(10)).expect("it waited for good")
}

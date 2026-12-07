//! A terminal window for a command the person is to see and use (a shell in a machine, an
//! agent taken up again), on a PC without Tern: the one the desktop names
//! (`xdg-terminal-exec`, then `$TERMINAL`), else the first of the usual ones that is installed.

use std::{
    env,
    ffi::OsStr,
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
};

use anyhow::{Context, Result, bail};

use crate::sources::workers;

/// The usual terminals, the first installed of which is taken when the desktop names none,
/// and how each is told to run a command: the words that come before it.
const KNOWN: [(&str, &[&str]); 9] = [
    ("kitty", &[]),
    ("foot", &[]),
    ("alacritty", &["-e"]),
    ("wezterm", &["start", "--"]),
    ("ghostty", &["-e"]),
    ("gnome-terminal", &["--"]),
    ("konsole", &["-e"]),
    ("xfce4-terminal", &["-x"]),
    ("xterm", &["-e"]),
];

/// Where `program` is among the folders of `path`, as `PATH` lists them, when it can be run.
pub fn on_path(program: &str, path: &OsStr) -> Option<PathBuf> {
    let runs =
        |file: &Path| fs::metadata(file).is_ok_and(|about| about.is_file() && about.permissions().mode() & 0o111 != 0);
    env::split_paths(path)
        .map(|folder| folder.join(program))
        .find(|file| runs(file))
}

/// Whether Tern is installed on this PC.
pub fn has_tern() -> bool {
    on_path("tern", &env::var_os("PATH").unwrap_or_default()).is_some()
}

/// The terminal that would be opened, and the words that start it before the command: from
/// `path` (as `PATH` lists folders) and `chosen` (`$TERMINAL`). `None` when there is none.
fn pick(path: &OsStr, chosen: Option<&OsStr>) -> Option<(String, Vec<String>)> {
    let words = |name: &str, before: &[&str]| (name.to_owned(), before.iter().map(|word| (*word).to_owned()).collect());
    if on_path("xdg-terminal-exec", path).is_some() {
        return Some(words("xdg-terminal-exec", &[]));
    }
    // `$TERMINAL` is a program, maybe with its folder; one Heron knows is told the way it takes,
    // any other the way most do: `-e`.
    if let Some(chosen) = chosen.and_then(OsStr::to_str).filter(|chosen| !chosen.is_empty()) {
        let name = Path::new(chosen).file_name().and_then(OsStr::to_str).unwrap_or(chosen);
        let before = KNOWN
            .iter()
            .find(|(known, _)| *known == name)
            .map_or(&["-e"][..], |(_, before)| before);
        let found = Path::new(chosen).is_absolute() && Path::new(chosen).is_file() || on_path(chosen, path).is_some();
        if found {
            return Some(words(chosen, before));
        }
    }
    KNOWN
        .iter()
        .find(|(name, _)| on_path(name, path).is_some())
        .map(|(name, before)| words(name, before))
}

/// The whole command line that runs `command` in `folder` in the terminal `picked`: the command
/// is started from a shell that goes into the folder first, so that it starts there whatever the
/// terminal does with the folder it is started in.
fn line(picked: &(String, Vec<String>), folder: &Path, command: &[String]) -> Vec<String> {
    let (program, before) = picked;
    let start = [
        "sh".to_owned(),
        "-c".to_owned(),
        r#"cd -- "$0" && exec "$@""#.to_owned(),
        folder.to_string_lossy().into_owned(),
    ];
    std::iter::once(program.clone())
        .chain(before.iter().cloned())
        .chain(start)
        .chain(command.iter().cloned())
        .collect()
}

/// Opens `command` in `folder` in a terminal window of its own, which outlives this one, and
/// says which terminal it was: "kitty".
pub fn open(folder: &Path, command: &[String]) -> Result<String> {
    let chosen = env::var_os("TERMINAL");
    let Some(picked) = pick(&env::var_os("PATH").unwrap_or_default(), chosen.as_deref()) else {
        bail!(
            "no terminal was found to open it in: set TERMINAL to yours (for example TERMINAL=kitty), or install \
             one such as kitty, foot or alacritty"
        );
    };
    let words = line(&picked, folder, command);
    let mut terminal = Command::new(&words[0]);
    terminal
        .args(&words[1..])
        .current_dir(folder)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    workers::on_its_own(&mut terminal);
    let mut window = terminal
        .spawn()
        .with_context(|| format!("could not start {}", picked.0))?;
    // Waited for here, so that it does not linger as a zombie when it is closed while this
    // window is open.
    thread::spawn(move || window.wait());
    Ok(picked.0)
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use super::*;

    /// A folder of programs that do nothing, named `names`, as a `PATH` of one folder.
    fn programs(names: &[&str]) -> (PathBuf, OsString) {
        let folder = heron_core::test_tmp().join(format!("heron-terminals-{}-{}", std::process::id(), names.join("-")));
        fs::create_dir_all(&folder).unwrap();
        for name in names {
            let file = folder.join(name);
            fs::write(&file, "#!/bin/sh\n").unwrap();
            fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let path = folder.clone().into_os_string();
        (folder, path)
    }

    #[test]
    fn the_terminal_the_desktop_names_comes_first_then_the_usual_ones() {
        let (folder, path) = programs(&["xterm", "alacritty", "xdg-terminal-exec"]);
        let picked = |chosen: Option<&str>| pick(&path, chosen.map(OsStr::new)).map(|(name, _)| name);
        assert_eq!(picked(None).as_deref(), Some("xdg-terminal-exec"));
        fs::remove_file(folder.join("xdg-terminal-exec")).unwrap();
        // `$TERMINAL`, when it is there; else the first of the usual ones in order.
        assert_eq!(picked(Some("xterm")).as_deref(), Some("xterm"));
        assert_eq!(picked(Some("not-installed")).as_deref(), Some("alacritty"));
        assert_eq!(picked(None).as_deref(), Some("alacritty"));
        assert_eq!(picked(Some("")).as_deref(), Some("alacritty"));
        let (_, empty) = programs(&[]);
        assert_eq!(pick(&empty, None), None);
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn each_terminal_is_told_to_run_the_command_in_its_folder_its_own_way() {
        let (folder, path) = programs(&["kitty", "alacritty", "wezterm", "myterm"]);
        let command = ["claude".to_owned(), "--resume".to_owned(), "c0ffee".to_owned()];
        let at = Path::new("/home/me/my project");
        let start = [
            "sh",
            "-c",
            r#"cd -- "$0" && exec "$@""#,
            "/home/me/my project",
            "claude",
            "--resume",
            "c0ffee",
        ];
        let line_of = |chosen: &str| {
            let picked = pick(&path, Some(OsStr::new(chosen))).unwrap();
            line(&picked, at, &command)
        };
        let expected = |before: &[&str]| -> Vec<String> {
            before
                .iter()
                .chain(start.iter())
                .map(|word| (*word).to_owned())
                .collect()
        };
        assert_eq!(line_of("kitty"), expected(&["kitty"]));
        assert_eq!(line_of("alacritty"), expected(&["alacritty", "-e"]));
        assert_eq!(line_of("wezterm"), expected(&["wezterm", "start", "--"]));
        // One Heron does not know is told with `-e`, as most take it.
        assert_eq!(line_of("myterm"), expected(&["myterm", "-e"]));
        fs::remove_dir_all(folder).unwrap();
    }

    /// The shell at the start goes into the folder and runs the command there, whatever the
    /// folder's name holds.
    #[test]
    fn the_command_runs_in_its_folder() {
        let folder = heron_core::test_tmp().join(format!("heron term's $folder {}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let words = line(&("true".to_owned(), Vec::new()), &folder, &["pwd".to_owned()]);
        let out = Command::new(&words[1])
            .args(&words[2..])
            .current_dir("/")
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), folder.to_string_lossy());
        fs::remove_dir_all(folder).unwrap();
    }
}

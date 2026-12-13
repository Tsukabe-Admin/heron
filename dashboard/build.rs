//! Turns Skerrie's design tokens into Rust constants before the window is compiled.
//!
//! Skerrie is the maker of Heron, Skua and Init Launcher; its tokens file names the colours,
//! typefaces, text sizes, spacing steps and corners the three share, so that they read as one
//! family. `assets/skerrie/tokens.json` is Heron's own copy of that file (Heron builds without
//! the Skerrie repository). This program reads it and writes `tokens.rs`, which `src/look.rs`
//! takes in: the window's colours and sizes are then fixed when it is built, as before, and a
//! token that is missing or misspelt stops the build instead of showing up as a wrong window.

use std::{env, fmt::Write as _, fs, path::Path};

use serde_json::Value;

const TOKENS: &str = "assets/skerrie/tokens.json";

fn main() {
    println!("cargo:rerun-if-changed={TOKENS}");
    let tokens = fs::read_to_string(TOKENS).unwrap_or_else(|error| panic!("{TOKENS} cannot be read: {error}"));
    let tokens: Value = serde_json::from_str(&tokens).unwrap_or_else(|error| panic!("{TOKENS} is not JSON: {error}"));
    let mut out = format!("// Made by build.rs from {TOKENS}: change that file, not this one.\n");

    // Each colour by its name: `"ink": "#1f2421"` becomes `INK`.
    let colours = tokens["colour"].as_object().expect("`colour` is a table of names");
    for (name, hex) in colours {
        let digits = hex.as_str().and_then(|hex| hex.strip_prefix('#')).unwrap_or_default();
        assert!(
            digits.len() == 6 && digits.bytes().all(|digit| digit.is_ascii_hexdigit()),
            "the colour `{name}` is not written as #rrggbb"
        );
        writeln!(out, "pub const {}: Color = color!(0x{digits});", name.to_uppercase()).unwrap();
    }
    // The wall of each mode is one of those colours.
    for mode in ["light", "dark"] {
        let ground = word(&tokens["wall"][mode]["ground"], "a wall's ground");
        assert!(
            colours.contains_key(ground),
            "the {mode} wall is `{ground}`, which is no colour"
        );
        writeln!(
            out,
            "pub const WALL_{}: Color = {};",
            mode.to_uppercase(),
            ground.to_uppercase()
        )
        .unwrap();
    }
    for size in ["small", "body", "large"] {
        let pixels = number(&tokens["type"]["size"][size], "a text size");
        writeln!(out, "pub const SIZE_{}: f32 = {pixels:?};", size.to_uppercase()).unwrap();
    }
    list(&mut out, "SPACE", &tokens["space"]["scale"]);
    list(&mut out, "CORNER", &tokens["corner"]["scale"]);
    for role in ["name", "compact", "text", "code"] {
        let family = word(&tokens["type"][role]["family"], "a typeface's family");
        writeln!(out, "pub const {}_FAMILY: &str = {family:?};", role.to_uppercase()).unwrap();
    }
    for (name, weight) in [
        ("TEXT", &tokens["type"]["text"]["weight"]),
        ("STRONG", &tokens["type"]["text"]["strong"]),
        ("CODE", &tokens["type"]["code"]["weight"]),
    ] {
        writeln!(
            out,
            "pub const {name}_WEIGHT: Weight = Weight::{};",
            weight_name(weight)
        )
        .unwrap();
    }

    let folder = env::var("OUT_DIR").expect("cargo names the folder for what a build script makes");
    fs::write(Path::new(&folder).join("tokens.rs"), out).expect("the constants can be written");
}

fn word<'a>(value: &'a Value, what: &str) -> &'a str {
    value
        .as_str()
        .unwrap_or_else(|| panic!("{what} is missing from {TOKENS}"))
}

fn number(value: &Value, what: &str) -> f64 {
    value
        .as_f64()
        .unwrap_or_else(|| panic!("{what} is missing from {TOKENS}"))
}

/// A list of numbers as an array: `"scale": [2, 4, 8]` becomes `[2.0, 4.0, 8.0]`.
fn list(out: &mut String, name: &str, values: &Value) {
    let values = values
        .as_array()
        .unwrap_or_else(|| panic!("the list for {name} is missing from {TOKENS}"));
    let values: Vec<f64> = values.iter().map(|value| number(value, "a step")).collect();
    writeln!(out, "pub const {name}: [f32; {}] = {values:?};", values.len()).unwrap();
}

/// A weight as the tokens write it (600) by the name Iced gives it (`Semibold`).
fn weight_name(weight: &Value) -> &'static str {
    match weight.as_u64() {
        Some(400) => "Normal",
        Some(500) => "Medium",
        Some(600) => "Semibold",
        Some(700) => "Bold",
        Some(800) => "ExtraBold",
        Some(900) => "Black",
        _ => panic!("{weight} is no weight Iced has a name for (400 to 900 in hundreds)"),
    }
}

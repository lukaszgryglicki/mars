//! The command line as a person meets it: help and usage mistakes, run through the real binary.

use std::process::{Command, Output};

fn marsrover(args: &[&str]) -> Output {
    // no window and no data are needed by any of these commands
    Command::new(env!("CARGO_BIN_EXE_marsrover")).args(args).env("MARS_DATA", std::env::temp_dir().join("marsrover_cli_test_no_data")).output().expect("the binary runs")
}

#[test]
fn help_is_printed_for_every_command_and_is_not_an_error() {
    for args in [&["help"][..], &["--help"], &["play", "--help"], &["screenshot", "-h"], &["selftest", "--help"], &["ctx-fetch", "--help"], &["ctx-import", "-h"]] {
        let out = marsrover(args);
        assert_eq!(out.status.code(), Some(0), "{:?}", args);
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(text.contains("PLAY OPTIONS") && text.contains("ctx-fetch"), "{:?}: {}", args, text);
    }
}

#[test]
fn the_window_picture_and_sound_switches_are_documented_and_bad_values_are_refused_before_a_window_opens() {
    let help = String::from_utf8_lossy(&marsrover(&["help"]).stdout).to_string();
    for switch in ["--no-sound", "--size", "--resolution", "--fullscreen", "--labels", "--random-level", "--radio-level", "--max-slope", "--allow-params-edit"] {
        assert!(help.contains(switch), "{} is not in the help", switch);
    }
    for (args, said) in [
        (&["play", "--size", "123x45"][..], "the window sizes are 400x300, 512x384, 640x480, 800x600, 1024x768"),
        (&["play", "--resolution", "huge"], "auto, low 320x168, medium 480x252, high 640x336"),
        (&["play", "--no-sound=1"], "--no-sound takes no value"),
        (&["play", "--allow-params-edit=1"], "--allow-params-edit takes no value"),
        (&["play", "--radio-level", "2.5"], "--radio-level must be between 0 and 2"),
        (&["play", "--radio-level", "-0.1"], "--radio-level must be between 0 and 2"),
        (&["play", "--radio-level", "loud"], "--radio-level: \"loud\" is not a valid number"),
        (&["play", "--radio", "1"], "unknown option --radio"),
        (&["play", "--random-level", "3"], "--random-level must be between 0 and 2"),
        (&["play", "--max-slope", "3"], "--max-slope must be between 4 and 60 degrees"),
        (&["play", "--max-slope", "61"], "--max-slope must be between 4 and 60 degrees"),
        (&["play", "--max-slope", "steep"], "--max-slope: \"steep\" is not a valid number"),
    ] {
        let out = marsrover(args);
        assert_eq!(out.status.code(), Some(1), "{:?}", args);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains(said), "{:?}: {}", args, err);
    }
}

#[test]
fn the_download_commands_without_anything_to_do_say_so() {
    for cmd in ["ctx-import", "ctx-fetch"] {
        let out = marsrover(&[cmd]);
        assert_eq!(out.status.code(), Some(2), "{}", cmd);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains(&format!("{} needs at least one operand", cmd)) && err.contains("USAGE"), "{}", err);
        // a data directory alone is no operand either
        let out = marsrover(&[cmd, "--data", "somewhere"]);
        assert_eq!(out.status.code(), Some(2), "{} --data", cmd);
    }
    // a wrong operand is still a plain failure
    let out = marsrover(&["ctx-fetch", "not-a-tile"]);
    assert_eq!(out.status.code(), Some(1));
    std::fs::remove_dir_all(std::env::temp_dir().join("marsrover_cli_test_no_data")).ok();
}

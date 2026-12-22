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

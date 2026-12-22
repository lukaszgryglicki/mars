//! The command line as a person meets it: help and usage mistakes, run through the real binary.

use std::process::{Command, Output};

fn marsrover(args: &[&str]) -> Output {
    // no window and no data are needed by any of these commands
    Command::new(env!("CARGO_BIN_EXE_marsrover")).args(args).env("MARS_DATA", std::env::temp_dir().join("marsrover_cli_test_no_data")).output().expect("the binary runs")
}

#[test]
fn help_is_printed_for_every_command_and_is_not_an_error() {
    for args in [&["help"][..], &["--help"], &["play", "--help"], &["screenshot", "-h"], &["selftest", "--help"], &["ctx-fetch", "--help"], &["ctx-import", "-h"], &["check-data", "--help"], &["convert-data", "--help"]] {
        let out = marsrover(args);
        assert_eq!(out.status.code(), Some(0), "{:?}", args);
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(text.contains("PLAY OPTIONS") && text.contains("ctx-fetch") && text.contains("convert-data"), "{:?}: {}", args, text);
    }
}

#[test]
fn convert_data_lists_what_it_would_do_checks_its_options_and_has_nothing_to_do_in_an_empty_folder() {
    let dir = std::env::temp_dir().join(format!("marsrover_cli_test_convert_{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(dir.join("dem")).unwrap();
    // a file that is no picture is only listed, with how it would be stored (the elevation model: every sample kept)
    std::fs::write(dir.join("dem/Mars_HRSC_MOLA_BlendDEM_Global_200mp_v2.tif"), b"x").unwrap();
    std::fs::create_dir_all(dir.join("bodies/maps")).unwrap();
    std::fs::write(dir.join("bodies/maps/mars_vis.png"), b"x").unwrap();
    let d = dir.to_str().unwrap();
    let out = marsrover(&["convert-data", "--list", "--data", d]);
    assert_eq!(out.status.code(), Some(0));
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("dem/Mars_HRSC_MOLA_BlendDEM_Global_200mp_v2.tif") && text.contains("lossless"), "{}", text);
    assert!(text.contains("bodies/maps/mars_vis.png") && text.contains("lossy, distance"), "{}", text);
    assert!(text.contains("sets (JPEG XL) that are there:"), "{}", text);
    // a pattern chooses
    let out = marsrover(&["convert-data", "--list", "--data", d, "mars_vis"]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("mars_vis.png") && !text.contains("BlendDEM"), "{}", text);
    // the options are checked, and nothing is touched by a mistake
    for bad in [&["--everything"][..], &["--jobs"], &["--jobs", "0"], &["--budget-gb", "many"]] {
        let mut args = vec!["convert-data", "--data", d];
        args.extend_from_slice(bad);
        let out = marsrover(&args);
        assert_eq!(out.status.code(), Some(2), "{:?}", bad);
        assert!(String::from_utf8_lossy(&out.stderr).contains("convert-data:"), "{:?}", bad);
    }
    assert!(dir.join("dem/Mars_HRSC_MOLA_BlendDEM_Global_200mp_v2.tif").exists() && dir.join("bodies/maps/mars_vis.png").exists());
    // a folder without rasters: nothing to do, and no failure
    let empty = dir.join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    let out = marsrover(&["convert-data", "--data", empty.to_str().unwrap()]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.code() == Some(0) || err.contains("needs the JPEG XL tools"), "{}{}", String::from_utf8_lossy(&out.stdout), err);
    std::fs::remove_dir_all(&dir).ok();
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
fn check_data_says_what_is_missing_and_fails_only_when_the_game_cannot_start() {
    let nowhere = std::env::temp_dir().join("marsrover_cli_test_check_data_nowhere");
    std::fs::remove_dir_all(&nowhere).ok();
    let out = marsrover(&["check-data", "--data", nowhere.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(1), "no data: the game cannot start");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("MISSING  elevation model") && text.contains("the game cannot start") && text.contains("make data"), "{}", text);
    // the options are checked
    let out = marsrover(&["check-data", "--everything"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("check-data: unknown option --everything"));
    // the files that the game cannot do without are enough to start; --all wants everything
    for f in ["spice/de440s.bsp", "spice/mar099s.bsp", "dem/Mars_HRSC_MOLA_BlendDEM_Global_200mp_v2.tif"] {
        let p = nowhere.join(f);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, b"x").unwrap();
    }
    let dir = nowhere.to_str().unwrap();
    let out = marsrover(&["check-data", "--data", dir]);
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stdout));
    assert!(String::from_utf8_lossy(&out.stdout).contains("the game starts"));
    assert_eq!(marsrover(&["check-data", "--all", "--data", dir]).status.code(), Some(1));
    std::fs::remove_dir_all(&nowhere).ok();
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

//! `sonolink bench` through the simulated phone-to-phone channel: the
//! profiles meant for a room must restore every file, and no transfer may
//! ever deliver a wrong file.

use std::process::Command;

fn bench(args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_sonolink")).arg("bench").args(args).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn room_profiles_survive_the_phone_channel() {
    let table = bench(&["--quick", "--trials", "3", "--profile", "normal", "--profile", "fast"]);
    let rows: Vec<&str> = table.lines().filter(|l| l.starts_with("| normal") || l.starts_with("| fast")).collect();
    assert_eq!(rows.len(), 4, "{table}");
    for row in rows {
        let cells: Vec<&str> = row.split('|').map(str::trim).collect();
        assert_eq!(cells[3], "3/3", "{row}");
        assert_eq!(cells[9], "0", "{row}");
    }
}

#[test]
fn the_channel_fingerprint_is_frozen() {
    // Changing the simulator invalidates docs/BENCH.md: measure again, then update this value.
    assert_eq!(sonolink_sim::Params::nominal().fingerprint(), "4c44edfd538498ba");
}

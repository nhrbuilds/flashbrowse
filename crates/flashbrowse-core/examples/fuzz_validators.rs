//! Fuzz harness for the emulation validators and the name collapser.
//!
//! Reads one line per case from stdin and prints one answer per line, so a
//! randomized corpus can be checked from the outside.
fn main() {
    use std::io::Read;
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input).expect("stdin");
    for line in input.lines() {
        println!(
            "{} {}",
            flashbrowse_core::is_timezone_id(line),
            flashbrowse_core::is_locale_tag(line)
        );
    }
}

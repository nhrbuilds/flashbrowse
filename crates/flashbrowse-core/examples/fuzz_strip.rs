//! Fuzz harness for the credential redaction.
//!
//! Reads one URL per line from stdin and prints the redacted form, so a
//! randomized corpus can be checked from the outside.
fn main() {
    use std::io::Read;
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input).expect("stdin");
    for line in input.lines() {
        println!(
            "{}",
            flashbrowse_core::observability_session::strip_url_credentials(line)
        );
    }
}

//! Whether the Tauri updater would accept a signature (the check of
//! tauri-plugin-updater 2.14.1, with the crate it uses), for sign.test.sh:
//!
//! ```text
//! updater-accepts <file> <file.sig> <public key, as in tauri.conf.json> <announced version>
//! ```

use std::process::ExitCode;

#[path = "../src/updater_check.rs"]
mod updater_check;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [file, signature, public_key, version] = args.as_slice() else {
        eprintln!("usage: updater-accepts <file> <file.sig> <public key> <version>");
        return ExitCode::from(2);
    };
    let checked = std::fs::read(file)
        .and_then(|data| Ok((data, std::fs::read_to_string(signature)?)))
        .map_err(|e| e.to_string())
        .and_then(|(data, signature)| updater_check::updater_verifies(&data, &signature, public_key, version));
    match checked {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("updater-accepts: {why}");
            ExitCode::FAILURE
        }
    }
}

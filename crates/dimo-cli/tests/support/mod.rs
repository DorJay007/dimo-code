use std::process::Command;

pub fn cli() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_dimo-code"));
    command.env_clear();
    // Windows needs its system and temporary directories even for an otherwise
    // isolated CLI (networking, process startup and shell output storage).
    #[cfg(windows)]
    for key in ["SystemRoot", "WINDIR", "TEMP", "TMP", "ComSpec", "PATHEXT"] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    command
}

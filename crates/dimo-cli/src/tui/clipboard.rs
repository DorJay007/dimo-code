use anyhow::{Result, bail};
use std::{
    io::{self, Write},
    process::{Command, Stdio},
};

const MAX_COPY_BYTES: usize = 256 * 1024;

pub(super) fn copy_text(text: &str) -> Result<usize> {
    if text.trim().is_empty() {
        bail!("没有可复制的内容");
    }
    let slice = if text.len() > MAX_COPY_BYTES {
        &text[..text.floor_char_boundary(MAX_COPY_BYTES)]
    } else {
        text
    };
    let lines = slice.lines().count().max(1);

    if try_native_clipboard(slice) {
        return Ok(lines);
    }

    // Fallback: OSC 52 terminal clipboard escape sequence
    let encoded = base64_encode(slice.as_bytes());
    let mut out = io::stdout();
    write!(out, "\x1b]52;c;{encoded}\x07")?;
    out.flush()?;
    Ok(lines)
}

fn try_native_clipboard(text: &str) -> bool {
    let candidates: &[(&str, &[&str])] = if cfg!(target_os = "macos") {
        &[("pbcopy", &[])]
    } else {
        &[
            ("wl-copy", &[]),
            ("xclip", &["-selection", "clipboard"]),
            ("xsel", &["--clipboard", "--input"]),
        ]
    };

    for &(program, args) in candidates {
        let mut cmd = Command::new(program);
        dimo_core::process_group::configure_process_group(&mut cmd);
        let Ok(mut child) = cmd
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        else {
            continue;
        };
        let wrote = child
            .stdin
            .take()
            .is_some_and(|mut stdin| stdin.write_all(text.as_bytes()).is_ok());
        if wrote && child.wait().is_ok_and(|status| status.success()) {
            return true;
        }
        let _ = dimo_core::process_group::terminate_child_process_group(
            &mut child,
            std::time::Duration::from_millis(100),
        );
    }
    false
}

fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(chunk.get(1).copied().unwrap_or(0));
        let b2 = u32::from(chunk.get(2).copied().unwrap_or(0));
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_base64_for_osc52() {
        assert_eq!(base64_encode(b"dimo"), "ZGltbw==");
        assert_eq!(base64_encode(b"hello world"), "aGVsbG8gd29ybGQ=");
    }
}

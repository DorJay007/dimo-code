use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{fs::File, io::Read, path::Path};

pub const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024; // 10 MiB

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageAttachment {
    pub kind: String,
    pub path: String,
    pub media_type: String,
    pub bytes: usize,
    pub base64: String,
}

impl ImageAttachment {
    pub fn data_uri(&self) -> String {
        format!("data:{};base64,{}", self.media_type, self.base64)
    }
}

/// Deterministic zero-dependency RFC 4648 Base64 encoder.
pub fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let mut chunks = input.chunks_exact(3);
    for chunk in chunks.by_ref() {
        let n = ((chunk[0] as u32) << 16) | ((chunk[1] as u32) << 8) | (chunk[2] as u32);
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(TABLE[((n >> 6) & 63) as usize] as char);
        out.push(TABLE[(n & 63) as usize] as char);
    }
    match chunks.remainder() {
        [a] => {
            let n = (*a as u32) << 16;
            out.push(TABLE[((n >> 18) & 63) as usize] as char);
            out.push(TABLE[((n >> 12) & 63) as usize] as char);
            out.push('=');
            out.push('=');
        }
        [a, b] => {
            let n = ((*a as u32) << 16) | ((*b as u32) << 8);
            out.push(TABLE[((n >> 18) & 63) as usize] as char);
            out.push(TABLE[((n >> 12) & 63) as usize] as char);
            out.push(TABLE[((n >> 6) & 63) as usize] as char);
            out.push('=');
        }
        _ => {}
    }
    out
}

pub fn detect_media_type(path: &Path, data: &[u8]) -> Result<&'static str> {
    let by_magic = if data.len() >= 8 && data.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if data.len() >= 3 && data.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if data.len() >= 12 && &data[0..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        Some("image/webp")
    } else if data.len() >= 6 && (data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a")) {
        Some("image/gif")
    } else {
        None
    };

    let by_ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .and_then(|ext| match ext.as_str() {
            "png" => Some("image/png"),
            "jpg" | "jpeg" => Some("image/jpeg"),
            "webp" => Some("image/webp"),
            "gif" => Some("image/gif"),
            _ => None,
        });

    match (by_magic, by_ext) {
        (Some(magic), Some(ext)) if magic == ext => Ok(magic),
        (Some(magic), None) => Ok(magic),
        (Some(magic), Some(_)) => Ok(magic),
        (None, _) => bail!("不支持的图片格式或文件头损坏（仅支持 PNG/JPEG/WebP/GIF）"),
    }
}

/// Load and validate a local image file with strict size, file-type, and magic-byte checks.
pub fn load_image(path: &Path) -> Result<ImageAttachment> {
    load_image_with_limit(path, MAX_IMAGE_BYTES)
}

pub fn load_image_with_limit(path: &Path, max_bytes: usize) -> Result<ImageAttachment> {
    let resolved = path
        .canonicalize()
        .with_context(|| format!("图片文件不存在：{}", path.display()))?;
    let meta = std::fs::metadata(&resolved)?;
    ensure!(meta.is_file(), "图片路径必须是普通文件");
    ensure!(meta.len() > 0, "图片文件为空");
    ensure!(
        meta.len() <= max_bytes as u64,
        "图片文件超过上限（最大 {} 字节）",
        max_bytes
    );

    let mut file = File::open(&resolved)?;
    let mut data = Vec::with_capacity(meta.len() as usize);
    file.by_ref()
        .take((max_bytes + 1) as u64)
        .read_to_end(&mut data)?;
    ensure!(!data.is_empty() && data.len() <= max_bytes, "图片文件体积超出限制");

    let media_type = detect_media_type(&resolved, &data)?;
    Ok(ImageAttachment {
        kind: "image".into(),
        path: resolved.display().to_string(),
        media_type: media_type.into(),
        bytes: data.len(),
        base64: encode_base64(&data),
    })
}

pub fn parse_message_attachments(value: &Value) -> Result<Vec<ImageAttachment>> {
    if value.is_null() {
        return Ok(Vec::new());
    }
    let arr = value.as_array().context("attachments 必须是数组")?;
    if arr.is_empty() {
        return Ok(Vec::new());
    }
    ensure!(arr.len() <= 16, "单条消息最多附加 16 张图片");
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let att: ImageAttachment =
            serde_json::from_value(item.clone()).context("不支持的附件格式")?;
        ensure!(
            att.kind == "image"
                && matches!(
                    att.media_type.as_str(),
                    "image/png" | "image/jpeg" | "image/webp" | "image/gif"
                )
                && !att.base64.is_empty(),
            "仅支持已编码的 PNG/JPEG/WebP/GIF 图片附件"
        );
        out.push(att);
    }
    Ok(out)
}

pub fn user_message_with_images(text: &str, images: &[ImageAttachment]) -> Value {
    if images.is_empty() {
        json!({"role": "user", "content": text})
    } else {
        json!({"role": "user", "content": text, "attachments": images})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TINY_PNG: &[u8] = &[
        0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, b'I', b'H', b'D',
        b'R',
    ];

    #[test]
    fn base64_and_image_validation_enforce_magic_and_size_limits() -> Result<()> {
        assert_eq!(encode_base64(b"hello"), "aGVsbG8=");
        assert_eq!(encode_base64(b"hi"), "aGk=");
        assert_eq!(encode_base64(b"abc"), "YWJj");

        let dir = tempfile::tempdir()?;
        let png = dir.path().join("shot.png");
        std::fs::write(&png, TINY_PNG)?;
        let att = load_image(&png)?;
        assert_eq!(att.media_type, "image/png");
        assert_eq!(att.bytes, TINY_PNG.len());
        assert_eq!(att.base64, encode_base64(TINY_PNG));
        assert!(att.data_uri().starts_with("data:image/png;base64,"));

        // Reject oversized image
        assert!(load_image_with_limit(&png, 8).is_err());

        // Reject non-image spoofed extension
        let fake = dir.path().join("fake.png");
        std::fs::write(&fake, b"not a png at all")?;
        assert!(load_image(&fake).is_err());

        // Reject missing file
        assert!(load_image(&dir.path().join("absent.png")).is_err());
        Ok(())
    }
}

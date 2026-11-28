//! Системный буфер обмена для файлов и картинок.
//!
//! Вебвью отдаёт вставку не всегда: файл, скопированный в Finder, WKWebView
//! показывает только именем, а без поля ввода в фокусе событие вставки не
//! приходит вовсе. Поэтому файлы и картинки читаются и кладутся в буфер ядром,
//! напрямую через систему, — так, как это делает любое приложение.

use anyhow::{anyhow, Result};
use clipboard_rs::{
    common::RustImage, Clipboard, ClipboardContent, ClipboardContext, ContentFormat, RustImageData,
};
use std::path::{Path, PathBuf};

/// Что лежит в буфере из того, что можно прикрепить.
pub enum Pasted {
    /// Файлы, скопированные в Finder или проводнике.
    Files(Vec<PathBuf>),
    /// Картинка без файла: снимок экрана, «скопировать изображение» в браузере.
    Png(Vec<u8>),
    Nothing,
}

fn context() -> Result<ClipboardContext> {
    ClipboardContext::new().map_err(|err| anyhow!("буфер обмена недоступен: {err}"))
}

/// Прочитать буфер. Файлы важнее картинки: Finder кладёт рядом с файлом его
/// значок, и вставился бы значок вместо самого файла.
pub fn read() -> Result<Pasted> {
    let ctx = context()?;
    if ctx.has(ContentFormat::Files) {
        let files = ctx
            .get_files()
            .unwrap_or_default()
            .iter()
            .map(|raw| local_path(raw))
            .filter(|path| path.is_file())
            .collect::<Vec<_>>();
        if !files.is_empty() {
            return Ok(Pasted::Files(files));
        }
    }
    if ctx.has(ContentFormat::Image) {
        let image = ctx
            .get_image()
            .map_err(|err| anyhow!("картинка из буфера не читается: {err}"))?;
        let png = image
            .to_png()
            .map_err(|err| anyhow!("картинка из буфера не перекодировалась: {err}"))?;
        return Ok(Pasted::Png(png.get_bytes().to_vec()));
    }
    Ok(Pasted::Nothing)
}

/// Положить файл в буфер. Картинку — ещё и изображением: тогда она
/// вставится и в мессенджер, и в редактор, а не только в папку.
pub fn write(path: &Path, is_image: bool) -> Result<()> {
    let ctx = context()?;
    let path_text = path.to_string_lossy().to_string();
    let mut contents = vec![ClipboardContent::Files(vec![path_text.clone()])];
    if is_image {
        if let Ok(image) = RustImageData::from_path(&path_text) {
            contents.insert(0, ClipboardContent::Image(image));
        }
    }
    ctx.set(contents)
        .map_err(|err| anyhow!("в буфер обмена не положилось: {err}"))
}

/// Путь из записи буфера: на macOS бывает `file:///…` с `%20` вместо пробелов.
fn local_path(raw: &str) -> PathBuf {
    let Some(rest) = raw.strip_prefix("file://") else {
        return PathBuf::from(raw);
    };
    PathBuf::from(percent_decode(rest))
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok();
            if let Some(value) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(value);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_urls_become_paths() {
        assert_eq!(
            local_path("file:///Users/me/My%20Photos/%D1%84%D0%BE%D1%82%D0%BE.jpg"),
            PathBuf::from("/Users/me/My Photos/фото.jpg")
        );
        assert_eq!(
            local_path(r"C:\Users\me\a.png"),
            PathBuf::from(r"C:\Users\me\a.png")
        );
        assert_eq!(local_path("file:///tmp/100%"), PathBuf::from("/tmp/100%"));
    }
}

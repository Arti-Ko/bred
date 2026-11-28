//! Открыть вложение так, как открывают файлы в системе: двойным щелчком.
//!
//! Раньше полученный файл можно было только сохранить и потом искать в
//! проводнике. Теперь его копия с настоящим именем ложится в `opened/` рядом с
//! хранилищем и открывается программой по умолчанию — или показывается в папке.

use anyhow::{anyhow, Context, Result};
use std::path::{Path, PathBuf};

/// Длиннее имена файловые системы режут по-разному — обрезаем сами.
const MAX_NAME: usize = 120;

/// Расширения, которые система запустила бы, а не открыла. Чужое такое по
/// одному нажатию не запускаем — только показываем в папке.
const EXECUTABLE: &[&str] = &[
    "exe",
    "msi",
    "bat",
    "cmd",
    "com",
    "scr",
    "pif",
    "cpl",
    "msc",
    "ps1",
    "psm1",
    "vbs",
    "vbe",
    "js",
    "jse",
    "wsf",
    "wsh",
    "hta",
    "lnk",
    "url",
    "reg",
    "jar",
    "app",
    "command",
    "sh",
    "tool",
    "pkg",
    "mpkg",
    "workflow",
    "scpt",
    "applescript",
    "terminal",
    "inetloc",
    "appimage",
    "run",
    "deb",
    "rpm",
];

/// Картинка ли это по имени — для буфера обмена.
pub fn is_image(name: &str) -> bool {
    Path::new(name.trim())
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "tif" | "tiff"
            )
        })
        .unwrap_or(false)
}

/// Запустила бы система файл с таким именем вместо того, чтобы открыть.
pub fn is_executable(name: &str) -> bool {
    Path::new(name.trim())
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| EXECUTABLE.contains(&ext.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

/// Имя, которое безопасно положить на диск: без пути, без запрещённых знаков.
///
/// Имя приходит от собеседника, а он может прислать `../../.bashrc` или
/// `C:\Windows\x.dll` — из такого остаётся только последнее звено.
pub fn safe_name(name: &str) -> String {
    let last = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let cleaned: String = last
        .chars()
        .map(|c| match c {
            ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.').trim();
    if trimmed.is_empty() {
        return "файл".into();
    }
    // Режем по символам, сохраняя расширение: «очень длинное….pdf».
    if trimmed.chars().count() <= MAX_NAME {
        return trimmed.to_string();
    }
    let ext = Path::new(trimmed)
        .extension()
        .and_then(|e| e.to_str())
        .filter(|e| e.chars().count() <= 10)
        .map(|e| format!(".{e}"))
        .unwrap_or_default();
    let keep = MAX_NAME - ext.chars().count();
    let stem: String = trimmed.chars().take(keep).collect();
    format!("{stem}{ext}")
}

/// Копия файла из хранилища с настоящим именем — для системных программ.
///
/// Папка своя на каждый хеш: два разных «photo.jpg» не затирают друг друга,
/// а повторное открытие того же файла копию не повторяет.
pub fn named_copy(stored: &Path, tag: &str, name: &str) -> Result<PathBuf> {
    let data = stored
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| anyhow!("хранилище файлов не найдено"))?;
    let dir = data.join("opened").join(safe_name(tag));
    std::fs::create_dir_all(&dir).context("папка для открытых файлов не создалась")?;
    let target = dir.join(safe_name(name));
    let fresh = std::fs::metadata(&target)
        .ok()
        .zip(std::fs::metadata(stored).ok())
        .is_some_and(|(copy, orig)| copy.len() == orig.len());
    if !fresh {
        std::fs::copy(stored, &target).context("файл не скопировался для открытия")?;
    }
    Ok(target)
}

/// Открыть программой по умолчанию.
pub fn open(path: &Path) -> Result<()> {
    spawn(open_command(path))
}

/// Показать в Finder или проводнике, с выделенным файлом.
pub fn reveal(path: &Path) -> Result<()> {
    spawn(reveal_command(path))
}

fn spawn(mut command: std::process::Command) -> Result<()> {
    // Код возврата не ждём: проводник Windows отвечает единицей даже на успех,
    // а программа, открывшая файл, может жить сколько угодно.
    command.spawn().context("система не открыла файл")?;
    Ok(())
}

#[cfg(target_os = "macos")]
fn open_command(path: &Path) -> std::process::Command {
    let mut c = std::process::Command::new("open");
    c.arg(path);
    c
}

#[cfg(target_os = "macos")]
fn reveal_command(path: &Path) -> std::process::Command {
    let mut c = std::process::Command::new("open");
    c.arg("-R").arg(path);
    c
}

#[cfg(windows)]
fn open_command(path: &Path) -> std::process::Command {
    let mut c = std::process::Command::new("explorer");
    c.arg(path);
    c
}

#[cfg(windows)]
fn reveal_command(path: &Path) -> std::process::Command {
    let mut c = std::process::Command::new("explorer");
    c.arg(format!("/select,{}", path.display()));
    c
}

#[cfg(not(any(target_os = "macos", windows)))]
fn open_command(path: &Path) -> std::process::Command {
    let mut c = std::process::Command::new("xdg-open");
    c.arg(path);
    c
}

#[cfg(not(any(target_os = "macos", windows)))]
fn reveal_command(path: &Path) -> std::process::Command {
    let mut c = std::process::Command::new("xdg-open");
    c.arg(path.parent().unwrap_or(path));
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn foreign_paths_lose_everything_but_the_name() {
        assert_eq!(safe_name("../../.bashrc"), "bashrc");
        assert_eq!(safe_name(r"C:\Windows\evil.dll"), "evil.dll");
        assert_eq!(safe_name("отчёт: итог?.pdf"), "отчёт_ итог_.pdf");
        assert_eq!(safe_name("  "), "файл");
        assert_eq!(safe_name(".."), "файл");
        assert_eq!(safe_name("фото\n.jpg"), "фото_.jpg");
    }

    #[test]
    fn long_names_keep_their_extension() {
        let long = format!("{}.pdf", "я".repeat(300));
        let safe = safe_name(&long);
        assert_eq!(safe.chars().count(), MAX_NAME);
        assert!(safe.ends_with(".pdf"));
    }

    #[test]
    fn programs_are_not_launched() {
        for name in [
            "setup.exe",
            "RUN.BAT",
            "a.command",
            "x.ps1",
            "ярлык.lnk",
            "a.sh",
        ] {
            assert!(is_executable(name), "{name} — запускается");
        }
        for name in [
            "фото.jpg",
            "doc.pdf",
            "music.mp3",
            "архив.zip",
            "без расширения",
        ] {
            assert!(!is_executable(name), "{name} — открывается");
        }
    }

    #[test]
    fn copy_gets_real_name_and_is_reused() {
        let root = std::env::temp_dir().join(format!("bred-files-{}", std::process::id()));
        let blobs = root.join("blobs");
        std::fs::create_dir_all(&blobs).unwrap();
        let stored = blobs.join("abcdef");
        std::fs::write(&stored, b"jpeg").unwrap();

        let copy = named_copy(&stored, "abcdef12", "../котик.jpg").unwrap();
        assert_eq!(copy, root.join("opened").join("abcdef12").join("котик.jpg"));
        assert_eq!(std::fs::read(&copy).unwrap(), b"jpeg");
        assert_eq!(named_copy(&stored, "abcdef12", "котик.jpg").unwrap(), copy);
        std::fs::remove_dir_all(&root).ok();
    }
}

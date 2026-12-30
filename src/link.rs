//! Łączność okna z AI. Serwer MCP działa jako osobny proces, więc oba czytają i zapisują
//! ten sam plik projektu obok filmu; blokada pilnuje, żeby nie nadpisały się nawzajem.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::project::Project;

fn dir() -> PathBuf {
    std::env::var_os("TRANSCRIBVISION_DATA").map(PathBuf::from).unwrap_or_else(|| dirs::data_dir().unwrap_or_else(std::env::temp_dir).join("TranscribVision"))
}

/// Co jest teraz otwarte w oknie.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Active {
    pub video: PathBuf,
    /// Głowica w czasie źródła (s).
    pub playhead: f64,
    /// Fragment wybrany w zakładce „Montaż AI”.
    pub shot: Option<u64>,
}

fn write_json(name: &str, v: &impl Serialize) -> Result<()> {
    std::fs::create_dir_all(dir())?;
    let tmp = dir().join(format!("{name}.{}", std::process::id()));
    std::fs::write(&tmp, serde_json::to_vec(v)?)?;
    std::fs::rename(tmp, dir().join(name))?;
    Ok(())
}

pub fn set_active(a: &Active) -> Result<()> {
    write_json("aktywny.json", a)
}

pub fn active() -> Option<Active> {
    serde_json::from_slice(&std::fs::read(dir().join("aktywny.json")).ok()?).ok()
}

/// AI prosi okno o otwarcie pliku.
pub fn request_open(video: &Path) -> Result<()> {
    write_json("otworz.json", &video)
}

pub fn take_open_request() -> Option<PathBuf> {
    let p = dir().join("otworz.json");
    let v = std::fs::read(&p).ok()?;
    let _ = std::fs::remove_file(&p);
    serde_json::from_slice(&v).ok()
}

/// Wykonaj `f`, mając wyłączność na pliki projektów.
pub fn locked<T>(f: impl FnOnce() -> Result<T>) -> Result<T> {
    std::fs::create_dir_all(dir())?;
    let l = std::fs::OpenOptions::new().create(true).write(true).truncate(false).open(dir().join("projekt.lock"))?;
    l.lock().context("blokada projektu")?;
    let r = f();
    let _ = l.unlock();
    r
}

/// Wczytaj projekt, zmień i zapisz jako jedną całość.
pub fn edit<T>(video: &Path, f: impl FnOnce(&mut Project) -> Result<T>) -> Result<T> {
    locked(|| {
        let mut p = read(video)?;
        let r = f(&mut p)?;
        p.save()?;
        Ok(r)
    })
}

/// Projekt z dysku albo nowy. Uszkodzony plik to błąd, a nie pusty projekt, bo zapis skasowałby pracę.
pub fn read(video: &Path) -> Result<Project> {
    let side = Project::sidecar(video);
    if !side.exists() {
        return Ok(Project::new(video.into()));
    }
    Project::load(video).with_context(|| format!("nie można odczytać projektu {}", side.display()))
}

/// Postać projektu do porównań (kolejność pól stała).
pub fn snapshot(p: &Project) -> Vec<u8> {
    serde_json::to_vec(p).unwrap_or_default()
}

use crate::format;
use crate::model::Macro;
use std::{
    collections::HashMap,
    fs, io,
    path::{Path, PathBuf},
    sync::Mutex,
    thread,
    time::SystemTime,
};
use windows_sys::Win32::UI::Shell::{
    FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOF_WANTNUKEWARNING, SHFILEOPSTRUCTW, SHFileOperationW,
};

#[derive(Clone, Debug, PartialEq)]
pub struct Entry { pub name: String, pub path: PathBuf, pub steps: usize, pub duration: u64 }

/// Changed time and size of a file, and its steps and duration if it is not damaged
type Seen = ((SystemTime, u64), Option<(usize, u64)>);

/// A folder of .retrack files
pub struct Library {
    folder: PathBuf,
    /// So only new and changed files are read again
    seen: Mutex<HashMap<PathBuf, Seen>>,
}

impl Library {
    /// Creates the folder if needed
    pub fn open(folder: &Path) -> io::Result<Library> {
        // The Recycle Bin only takes full paths
        let folder = std::path::absolute(folder)?;
        fs::create_dir_all(&folder)?;
        Ok(Library { folder, seen: Mutex::default() })
    }

    /// Newest first. Damaged files are left out.
    pub fn list(&self) -> Vec<Entry> {
        let mut seen = self.seen.lock().unwrap();
        let mut files = Vec::new();
        for file in fs::read_dir(&self.folder).into_iter().flatten().flatten() {
            let path = file.path();
            if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("retrack")) {
                continue;
            }
            let Ok(meta) = file.metadata() else { continue };
            let Ok(changed) = meta.modified() else { continue };
            if !meta.is_file() {
                continue;
            }
            files.push((path, (changed, meta.len())));
        }

        // Several at once, because a virus scanner makes each new file slow to open
        let old = &*seen;
        let look = |(path, stamp): &(PathBuf, (SystemTime, u64))| {
            let info = match old.get(path) {
                // One that could not be read may only have been in use
                Some((s, info)) if s == stamp && info.is_some() => *info,
                _ => format::load(path).ok().map(|m| (m.steps.len(), m.duration())),
            };
            (path.clone(), (*stamp, info))
        };
        let new: HashMap<PathBuf, Seen> = thread::scope(|s| {
            let parts: Vec<_> = files
                .chunks(files.len().div_ceil(8).max(1))
                .map(|part| s.spawn(move || part.iter().map(look).collect::<Vec<_>>()))
                .collect();
            parts.into_iter().flat_map(|p| p.join().unwrap()).collect()
        });

        let mut list = Vec::new();
        for (path, ((changed, _), info)) in &new {
            if let Some((steps, duration)) = *info {
                let name = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
                list.push((*changed, Entry { name, path: path.clone(), steps, duration }));
            }
        }
        *seen = new;
        list.sort_by(|(a, x), (b, y)| b.cmp(a).then_with(|| x.name.cmp(&y.name)));
        list.into_iter().map(|(_, e)| e).collect()
    }

    /// Saves under this name, or "name 2" if it is taken
    pub fn add(&self, name: &str, m: &Macro) -> io::Result<Entry> {
        check_name(name)?;
        // It may have been deleted since the start
        fs::create_dir_all(&self.folder)?;
        let mut free = name.to_string();
        let mut n = 2;
        while self.path(&free).try_exists()? {
            free = format!("{name} {n}");
            n += 1;
        }
        let path = self.path(&free);
        format::save(&path, m)?;
        Ok(Entry { name: free, path, steps: m.steps.len(), duration: m.duration() })
    }

    /// Errors, without changing anything, if the name is empty, not allowed in Windows, or taken
    pub fn rename(&self, e: &Entry, name: &str) -> io::Result<Entry> {
        check_name(name)?;
        let path = self.path(name);
        // When only the letter case changes, the file that is there is this one
        if path.try_exists()? && fs::canonicalize(&path)? != fs::canonicalize(&e.path)? {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("There is already a macro called \"{name}\".")));
        }
        fs::rename(&e.path, &path)?;
        Ok(Entry { name: name.into(), path, ..e.clone() })
    }

    /// Moves it to the Recycle Bin. Windows asks first if the drive has none.
    pub fn delete(&self, e: &Entry) -> io::Result<()> {
        use std::os::windows::ffi::OsStrExt;
        fs::metadata(&e.path)?;
        // The list of files ends with two zeros
        let from: Vec<u16> = e.path.as_os_str().encode_wide().chain([0, 0]).collect();
        let mut op = SHFILEOPSTRUCTW {
            wFunc: FO_DELETE,
            pFrom: from.as_ptr(),
            fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT | FOF_WANTNUKEWARNING) as u16,
            ..Default::default()
        };
        let code = unsafe { SHFileOperationW(&mut op) };
        if code != 0 || op.fAnyOperationsAborted != 0 {
            return Err(io::Error::other(format!("Windows could not move \"{}\" to the Recycle Bin (error {code}).", e.name)));
        }
        Ok(())
    }

    fn path(&self, name: &str) -> PathBuf {
        self.folder.join(format!("{name}.retrack"))
    }
}

fn check_name(name: &str) -> io::Result<()> {
    let bad = |why: &str| Err(io::Error::new(io::ErrorKind::InvalidInput, why));
    if name.trim().is_empty() {
        return bad("Type a name first.");
    }
    if name.contains(|c: char| c < ' ' || "<>:\"/\\|?*".contains(c)) {
        return bad("A name cannot contain < > : \" / \\ | ? *");
    }
    if name.ends_with(['.', ' ']) {
        return bad("A name cannot end with a dot or a space.");
    }
    if name.encode_utf16().count() > 100 {
        return bad("This name is too long. Use 100 characters or fewer.");
    }
    // Windows keeps these for devices, also with something after a dot
    let base = name.split('.').next().unwrap_or_default().trim_end().to_ascii_uppercase();
    let port = base.strip_prefix("COM").or(base.strip_prefix("LPT"));
    if matches!(base.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        || port.is_some_and(|n| n.chars().count() == 1 && n.contains(|c| "123456789\u{b9}\u{b2}\u{b3}".contains(c)))
    {
        return bad("Windows does not allow this name. Try another one.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::tests::{sample, temp};
    use std::time::{Duration, Instant};

    fn names(lib: &Library) -> Vec<String> {
        lib.list().into_iter().map(|e| e.name).collect()
    }

    #[test]
    fn add_list_rename() {
        let dir = temp("library");
        let folder = dir.join("new").join("macros");
        let lib = Library::open(&folder).unwrap();
        let m = sample();
        let a = lib.add("Farm", &m).unwrap();
        let b = lib.add("farm", &m).unwrap();
        assert_eq!((a.name.as_str(), b.name.as_str()), ("Farm", "farm 2"));
        assert_eq!((a.steps, a.duration), (m.steps.len(), m.duration()));

        // Newest first, damaged files and other files left out
        let old = fs::File::options().write(true).open(&b.path).unwrap();
        old.set_modified(SystemTime::now() - Duration::from_secs(60)).unwrap();
        drop(old);
        fs::write(folder.join("broken.retrack"), "retrack 1\n5 m").unwrap();
        fs::write(folder.join("notes.txt"), "x").unwrap();
        assert_eq!(lib.list(), [a.clone(), b.clone()]);
        assert_eq!(lib.list(), [a.clone(), b.clone()]);

        assert!(lib.rename(&a, "FARM 2").is_err());
        let a = lib.rename(&a, "fARM").unwrap();
        assert_eq!(names(&lib), ["fARM", "farm 2"]);
        let a = lib.rename(&a, "fARM").unwrap();
        let a = lib.rename(&a, "Gr\u{fc}n \u{1F600}").unwrap();
        assert_eq!(names(&lib), ["Gr\u{fc}n \u{1F600}", "farm 2"]);

        // A changed file is read again
        format::save(&a.path, &Macro::default()).unwrap();
        assert_eq!(lib.list()[0].steps, 0);
        fs::remove_file(&a.path).unwrap();
        assert!(lib.rename(&a, "x").is_err());
        assert!(lib.delete(&a).is_err());
        assert_eq!(names(&lib), ["farm 2"]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn bad_names() {
        for name in ["", "  ", "a/b", "a\\b", "..", "a:b", "a?", "a\n", "a.", "a ", "con", "NUL.x", "aux .x", "Com1", "lpt\u{b2}", &"x".repeat(101)] {
            assert!(check_name(name).is_err(), "{name:?}");
        }
        for name in ["a", "com", "COM10", "console", "v1.2 (new)", ".x", &"x".repeat(100)] {
            assert!(check_name(name).is_ok(), "{name:?}");
        }
    }

    /// Puts one small file in the Recycle Bin, so it only runs when asked
    #[test]
    #[ignore]
    fn recycle_bin() {
        let dir = temp("recycle");
        let lib = Library::open(&dir).unwrap();
        let e = lib.add("retrack recycle test", &sample()).unwrap();
        lib.delete(&e).unwrap();
        assert!(!e.path.exists());
        assert_eq!(lib.list(), []);
        println!("deleted {}", e.path.display());
        fs::remove_dir_all(dir).unwrap();
    }

    /// Run with: test --release -p engine speed -- --nocapture
    #[test]
    fn speed() {
        use crate::model::{Action, Step};
        let dir = temp("library-speed");
        let lib = Library::open(&dir).unwrap();
        let steps = (0..10_000).map(|i| Step { wait: 1000, action: Action::Move { x: i, y: i } }).collect();
        let first = lib.add("m", &Macro { steps, ..Default::default() }).unwrap();
        for i in 0..199 {
            fs::copy(&first.path, dir.join(format!("m{i}.retrack"))).unwrap();
        }
        // New files are slow once, while the virus scanner looks at them
        for (what, lib) in [("new files", &lib), ("known files", &Library::open(&dir).unwrap()), ("again", &lib)] {
            let t = Instant::now();
            assert_eq!(lib.list().len(), 200);
            println!("list() of 200 macros with 10,000 steps, {what}: {:?}", t.elapsed());
        }
        fs::remove_dir_all(dir).unwrap();
    }
}

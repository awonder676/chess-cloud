//! Sample databases for a brand-new library.
//!
//! A release has a `starter` folder beside the program. It is copied only into a data folder
//! that has never been used, so updating Talon cannot change or add to anyone's library, and
//! samples that were deleted do not come back.

use std::fs;
use std::io;
use std::path::Path;

/// Kept apart from `db`, so the user's own reference database never mixes with the samples
/// and takes their place as soon as it exists.
pub const DB: &str = "starter-db";
const UNFINISHED: &str = "starter-db.part";
const PLACEHOLDER: &str = "PUT_YOUR_PGNS_HERE.txt";

fn only_has(dir: &Path, allowed: impl Fn(&str) -> bool) -> bool {
    match fs::read_dir(dir) {
        Ok(entries) => entries
            .into_iter()
            .all(|e| e.is_ok_and(|e| e.file_name().to_str().is_some_and(&allowed))),
        Err(e) => e.kind() == io::ErrorKind::NotFound,
    }
}

/// True if Talon has never run with this data folder. Call it before anything writes there.
pub fn is_new(data_dir: &Path) -> bool {
    only_has(data_dir, |n| n == "MyWork" || n == UNFINISHED)
        && only_has(&data_dir.join("MyWork"), |n| n == PLACEHOLDER)
}

/// Copies the samples. Talon works without them, so a failure only leaves them out.
pub fn add(app_dir: &Path, data_dir: &Path) -> io::Result<()> {
    let from = app_dir.join("starter");
    if !from.join(DB).join("meta.json").is_file() {
        return Ok(());
    }
    let part = data_dir.join(UNFINISHED);
    let copied = copy_files(&from.join(DB), &part).and_then(|()| fs::rename(&part, data_dir.join(DB)));
    if copied.is_err() {
        let _ = fs::remove_dir_all(&part);
    }
    copied.and_then(|()| copy_files(&from.join("MyWork"), &data_dir.join("MyWork")))
}

fn copy_files(from: &Path, to: &Path) -> io::Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_files(&entry.path(), &target)?;
            continue;
        }
        fs::copy(entry.path(), &target)?;
        // Files installed as read-only must still be editable in the library.
        let mut access = fs::metadata(&target)?.permissions();
        if access.readonly() {
            #[allow(clippy::permissions_set_readonly_false)]
            access.set_readonly(false);
            fs::set_permissions(&target, access)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_go_only_into_a_library_that_was_never_used() {
        let root = std::env::temp_dir().join(format!("talon_starter_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let (app, data) = (root.join("app"), root.join("data"));
        fs::create_dir_all(app.join("starter").join(DB)).unwrap();
        fs::create_dir_all(app.join("starter/MyWork")).unwrap();
        fs::write(app.join("starter").join(DB).join("meta.json"), "{}").unwrap();
        fs::write(app.join("starter/MyWork/Sample.pgn"), "x").unwrap();
        // The folder that keeps older versions from importing into this database.
        fs::create_dir_all(app.join("starter").join(DB).join("dedup.bin")).unwrap();
        fs::write(app.join("starter").join(DB).join("dedup.bin/README.txt"), "x").unwrap();

        assert!(is_new(&data), "a folder that does not exist yet is new");
        fs::create_dir_all(data.join("MyWork")).unwrap();
        fs::write(data.join("MyWork").join(PLACEHOLDER), "").unwrap();
        // A first start that was cut off is tried again.
        fs::create_dir_all(data.join(UNFINISHED)).unwrap();
        assert!(is_new(&data));
        add(&app, &data).unwrap();
        assert!(data.join(DB).join("meta.json").is_file());
        assert!(data.join("MyWork/Sample.pgn").is_file());
        assert!(data.join(DB).join("dedup.bin/README.txt").is_file());
        assert!(!data.join(UNFINISHED).exists());

        // Deleted samples stay deleted: any other trace of use counts.
        fs::remove_dir_all(data.join(DB)).unwrap();
        fs::remove_file(data.join("MyWork/Sample.pgn")).unwrap();
        fs::write(data.join("backend-errors.log"), "").unwrap();
        assert!(!is_new(&data));

        for used in ["db", "desktop_settings.json", "MyWork/Openings.pgn", "MyWork/Prep"] {
            let other = root.join("used").join(used.replace('/', "_"));
            fs::create_dir_all(other.join("MyWork")).unwrap();
            fs::create_dir_all(other.join(used)).unwrap();
            assert!(!is_new(&other), "{used} means the library is in use");
        }
        fs::remove_dir_all(&root).unwrap();
    }
}

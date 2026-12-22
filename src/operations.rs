use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;

use crate::job::Progress;
use crate::scanner::{Entry, Kind, verify_copy};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Transfer {
    Copy,
    Move,
    VerifiedMove,
}

#[derive(Clone)]
pub struct Clipboard {
    pub mode: Transfer,
    sources: Arc<Vec<Entry>>,
    offset: usize,
}

impl Clipboard {
    pub fn new(mode: Transfer, sources: Vec<Entry>) -> Self {
        Self {
            mode,
            sources: Arc::new(sources),
            offset: 0,
        }
    }
    pub fn remaining(&self) -> &[Entry] {
        &self.sources[self.offset..]
    }
    pub fn advance(&mut self, completed: usize) {
        self.offset = (self.offset + completed).min(self.sources.len());
    }
}

pub enum Action {
    NewFolder(PathBuf),
    Rename(Entry, PathBuf),
    Paste(Clipboard, PathBuf),
    Trash { entry: Entry, keep: Option<Entry> },
    TrashMarked(Arc<Vec<Entry>>),
}

impl Action {
    pub fn label(&self) -> &'static str {
        match self {
            Self::NewFolder(_) => "Creating folder",
            Self::Rename(..) => "Renaming",
            Self::Paste(clip, _) if clip.mode == Transfer::Copy => "Copying",
            Self::Paste(..) => "Moving",
            Self::Trash { keep: Some(_), .. } => "Checking duplicate",
            Self::Trash { .. } | Self::TrashMarked(_) => "Moving to Trash",
        }
    }

    pub fn run(self, root: &Path, progress: &Progress) -> io::Result<String> {
        self.run_with_trash(root, progress, send_to_trash)
    }

    pub(crate) fn run_with_trash(
        self,
        root: &Path,
        progress: &Progress,
        trash: impl Fn(&Path) -> io::Result<()>,
    ) -> io::Result<String> {
        progress.check()?;
        match self {
            Self::NewFolder(path) => {
                fs::create_dir(&path)?;
                Ok(format!("Created {}", name(&path)))
            }
            Self::Rename(entry, path) => {
                protect(&entry, root)?;
                rename_exclusive(&entry.path, &path)?;
                Ok(format!("Renamed to {}", name(&path)))
            }
            Self::Paste(clip, dir) => {
                progress.total.store(clip.remaining().len() as u64, Relaxed);
                for source in clip.remaining() {
                    progress.check()?;
                    let target = dir.join(
                        source
                            .path
                            .file_name()
                            .ok_or_else(|| io::Error::other("Invalid source"))?,
                    );
                    let result = match clip.mode {
                        Transfer::Copy => copy(source, &target, progress, false).map(drop),
                        Transfer::Move | Transfer::VerifiedMove => {
                            protect(source, root)?;
                            progress.check()?;
                            match rename_exclusive(&source.path, &target) {
                                Err(e)
                                    if e.kind() == io::ErrorKind::CrossesDevices
                                        && clip.mode == Transfer::VerifiedMove =>
                                {
                                    verified_move(source, &target, progress, &trash)
                                }
                                result => result,
                            }
                        }
                    };
                    if let Err(error) = result {
                        return Err(io::Error::new(
                            error.kind(),
                            format!("{} — {error}", name(&source.path)),
                        ));
                    }
                    progress.items.fetch_add(1, Relaxed);
                }
                let verb = if clip.mode == Transfer::Copy {
                    "Copied"
                } else {
                    "Moved"
                };
                Ok(format!(
                    "{verb} {} to {}",
                    if clip.remaining().len() == 1 {
                        name(&clip.remaining()[0].path)
                    } else {
                        format!("{} items", clip.remaining().len())
                    },
                    dir.display()
                ))
            }
            Self::Trash { entry, keep } => {
                protect(&entry, root)?;
                if let Some(keep) = keep {
                    progress.verifying.store(true, Relaxed);
                    verify_copy(&entry, &keep, progress)?;
                }
                progress.check()?;
                trash(&entry.path)?;
                progress.items.store(1, Relaxed);
                Ok(format!("Moved {} to Trash", name(&entry.path)))
            }
            Self::TrashMarked(entries) => {
                let count = entries.len();
                progress.total.store(count as u64, Relaxed);
                // Reject a stale or protected selection before moving any item.
                // Check again immediately before each individual Trash call.
                for entry in entries.iter() {
                    progress.check()?;
                    protect(entry, root)
                        .map_err(|e| io::Error::other(format!("{} — {e}", name(&entry.path))))?;
                }
                for entry in entries.iter() {
                    progress.check()?;
                    protect(entry, root)
                        .and_then(|_| progress.check())
                        .and_then(|_| trash(&entry.path))
                        .map_err(|e| io::Error::other(format!("{} — {e}", name(&entry.path))))?;
                    progress.items.fetch_add(1, Relaxed);
                }
                let noun = if count == 1 { "item" } else { "items" };
                Ok(format!("Moved {count} {noun} to Trash"))
            }
        }
    }
}

pub fn name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

pub fn child(dir: &Path, input: &str) -> io::Result<PathBuf> {
    let path = Path::new(input);
    if input.trim().is_empty()
        || input.chars().any(char::is_control)
        || !matches!(path.components().next(), Some(Component::Normal(n)) if n == path.as_os_str())
    {
        return Err(io::Error::other("Enter one name without path separators"));
    }
    Ok(dir.join(input))
}

fn protect(entry: &Entry, root: &Path) -> io::Result<()> {
    entry.check_current()?;
    if entry.kind == Kind::Folder && root.starts_with(entry.path.canonicalize()?) {
        return Err(io::Error::other("The starting folder is protected"));
    }
    Ok(())
}

fn send_to_trash(path: &Path) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    let context = {
        use trash::macos::{DeleteMethod, TrashContextExtMacos};
        let mut context = trash::TrashContext::default();
        context.set_delete_method(DeleteMethod::NsFileManager);
        context
    };
    #[cfg(not(target_os = "macos"))]
    let context = trash::TrashContext::default();
    context.delete(path).map_err(io::Error::other)
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn rename_exclusive(from: &Path, to: &Path) -> io::Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE)?;
    Ok(())
}

#[cfg(windows)]
fn rename_exclusive(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::MoveFileExW;
    fn wide(path: &Path) -> io::Result<Vec<u16>> {
        let mut units: Vec<_> = path.as_os_str().encode_wide().collect();
        if units.contains(&0) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "Invalid path"));
        }
        units.push(0);
        Ok(units)
    }
    let from = wide(from)?;
    let to = wide(to)?;
    // SAFETY: Both NUL-terminated buffers live through the call. Zero flags
    // disallow replacement and the OS's implicit copy/delete fallback.
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
fn rename_exclusive(_from: &Path, _to: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "This platform lacks safe no-overwrite rename support",
    ))
}

// Stage one item at a time beside the destination. An incomplete copy is
// never published under the requested name, even on cancellation.
type VerifiedEntries = Vec<(Entry, Entry)>;

fn copy(
    source: &Entry,
    target: &Path,
    progress: &Progress,
    verify: bool,
) -> io::Result<VerifiedEntries> {
    progress.check()?;
    source.check_current()?;
    let dir = target
        .parent()
        .ok_or_else(|| io::Error::other("Missing destination"))?;
    if source.kind == Kind::Folder && dir.canonicalize()?.starts_with(source.path.canonicalize()?) {
        return Err(io::Error::other("Cannot copy a folder into itself"));
    }
    match fs::symlink_metadata(target) {
        Ok(_) => return Err(io::Error::other("Destination already exists")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let stage = tempfile::Builder::new().prefix(".wims-").tempdir_in(dir)?;
    let staged = stage.path().join("item");
    let mut pending = vec![(source.path.clone(), staged.clone())];
    let mut folders = Vec::new();
    let mut buffer = vec![0; 256 * 1024];
    while let Some((from, to)) = pending.pop() {
        progress.check()?;
        let meta = fs::symlink_metadata(&from)?;
        #[cfg(unix)]
        if meta.is_symlink() {
            std::os::unix::fs::symlink(fs::read_link(&from)?, to)?;
            continue;
        }
        if meta.is_dir() {
            fs::create_dir(&to)?;
            for item in fs::read_dir(&from)? {
                progress.check()?;
                let item = item?;
                pending.push((item.path(), to.join(item.file_name())));
            }
            folders.push((to, meta.permissions()));
        } else if meta.is_file() {
            let mut input = File::open(&from)?;
            let mut out = File::create_new(&to)?;
            loop {
                progress.check()?;
                let n = input.read(&mut buffer)?;
                if n == 0 {
                    break;
                }
                out.write_all(&buffer[..n])?;
                progress.bytes.fetch_add(n as u64, Relaxed);
            }
            if out.metadata()?.len() != meta.len()
                || input.metadata()?.modified().ok() != meta.modified().ok()
            {
                return Err(io::Error::other("Source changed during copy"));
            }
            out.set_permissions(meta.permissions())?;
            if verify {
                out.sync_all()?;
            }
        } else {
            return Err(io::Error::other(format!(
                "Cannot copy links or special files ({})",
                from.display()
            )));
        }
    }
    for (path, mode) in folders.into_iter().rev() {
        progress.check()?;
        #[cfg(unix)]
        if verify {
            File::open(&path)?.sync_all()?;
        }
        fs::set_permissions(path, mode)?;
    }
    let mut verified = if verify {
        progress.verifying.store(true, Relaxed);
        verify_tree(source, &staged, progress)?
    } else {
        Vec::new()
    };
    for (_, entry) in &mut verified {
        progress.check()?;
        let relative = entry.path.strip_prefix(&staged).map_err(io::Error::other)?;
        entry.path = if relative.as_os_str().is_empty() {
            target.to_owned()
        } else {
            target.join(relative)
        };
    }
    source.check_current()?;
    progress.check()?;
    rename_exclusive(&staged, target)?;
    Ok(verified)
}

pub fn open(path: &Path) -> io::Result<String> {
    #[cfg(target_os = "macos")]
    let mut command = std::process::Command::new("open");
    #[cfg(target_os = "windows")]
    let mut command = std::process::Command::new("explorer.exe");
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let mut command = std::process::Command::new("xdg-open");
    use std::process::Stdio;
    let status = command
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    if status.success() {
        Ok(format!("Opened {}", name(path)))
    } else {
        Err(io::Error::other(format!("Could not open {}", name(path))))
    }
}

// Compare each entry without following links. Retain the source snapshots so a
// change in an early file during a later comparison also aborts the move.
fn verify_tree(source: &Entry, staged: &Path, progress: &Progress) -> io::Result<VerifiedEntries> {
    let mut pending = vec![(source.path.clone(), staged.to_owned())];
    let mut checked = Vec::new();
    while let Some((from, to)) = pending.pop() {
        progress.check()?;
        let original = Entry::read(from)?;
        let copy = Entry::read(to)?;
        if original.kind != copy.kind {
            return Err(io::Error::other("File type changed during move"));
        }
        match original.kind {
            Kind::File => verify_copy(&original, &copy, progress)?,
            Kind::Folder => {
                let mut count = 0;
                for child in fs::read_dir(&original.path)? {
                    progress.check()?;
                    let child = child?;
                    pending.push((child.path(), copy.path.join(child.file_name())));
                    count += 1;
                }
                for child in fs::read_dir(&copy.path)? {
                    progress.check()?;
                    child?;
                    count -= 1;
                }
                if count != 0 {
                    return Err(io::Error::other("Folder contents changed during move"));
                }
            }
            Kind::Link => {
                if fs::read_link(&original.path)?.as_os_str()
                    != fs::read_link(&copy.path)?.as_os_str()
                {
                    return Err(io::Error::other("Link changed during move"));
                }
            }
            Kind::Other => return Err(io::Error::other("Cannot verify a special file")),
        }
        checked.push((original, copy));
    }
    for (original, copy) in checked.iter().rev() {
        progress.check()?;
        original.check_current()?;
        copy.check_current()?;
    }
    Ok(checked)
}

fn verified_move(
    source: &Entry,
    target: &Path,
    progress: &Progress,
    trash: impl Fn(&Path) -> io::Result<()>,
) -> io::Result<()> {
    let verified = copy(source, target, progress, true)?;
    // Once published, never roll the destination back. A failure at this
    // point leaves a verified copy that the user can inspect and recover.
    let finish = || -> io::Result<()> {
        #[cfg(unix)]
        if let Some(dir) = target.parent() {
            File::open(dir)?.sync_all()?;
        }
        // Recheck identity and modification time against the published names,
        // including every descendant, before releasing the source.
        for (original, published) in verified.into_iter().rev() {
            progress.check()?;
            published.check_current()?;
            original.check_current()?;
        }
        source.check_current()?;
        progress.check()?;
        progress.verifying.store(false, Relaxed);
        trash(&source.path)
    };
    finish().map_err(|error| {
        io::Error::other(format!(
            "Copy published. Source removal incomplete — {error}"
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn batch(root: &Path, names: &[&str]) -> Action {
        let entries = names
            .iter()
            .map(|n| Entry::read(root.join(n)).unwrap())
            .collect();
        Action::TrashMarked(Arc::new(entries))
    }

    #[test]
    fn trash_batch_moves_only_marked_items_and_keeps_folders_intact() {
        let root = tempdir().unwrap();
        let recovery = tempdir().unwrap();
        let dir = root.path();
        fs::create_dir(dir.join("album")).unwrap();
        fs::write(dir.join("album/nested"), b"song").unwrap();
        fs::write(dir.join("file"), b"marked").unwrap();
        fs::write(dir.join("other"), b"leave here").unwrap();
        let progress = Progress::default();
        let result = batch(dir, &["album", "file"])
            .run_with_trash(dir, &progress, |p| {
                fs::rename(p, recovery.path().join(name(p)))
            })
            .unwrap();
        assert_eq!(result, "Moved 2 items to Trash");
        assert_eq!(progress.items.load(Relaxed), 2);
        assert_eq!(progress.total.load(Relaxed), 2);
        assert_eq!(
            fs::read(recovery.path().join("album/nested")).unwrap(),
            b"song"
        );
        assert_eq!(fs::read(recovery.path().join("file")).unwrap(), b"marked");
        assert_eq!(fs::read(dir.join("other")).unwrap(), b"leave here");
    }

    #[test]
    fn batch_rejects_protected_or_stale_targets_before_any_moves() {
        let root = tempdir().unwrap();
        let dir = root.path();
        fs::write(dir.join("first"), b"first").unwrap();
        fs::create_dir(dir.join("parent")).unwrap();
        fs::create_dir(dir.join("parent/start")).unwrap();
        let start = dir.join("parent/start").canonicalize().unwrap();
        let progress = Progress::default();
        let protected = batch(dir, &["first", "parent"]);
        let result = protected.run_with_trash(&start, &progress, |_| panic!("protected batch"));
        assert!(result.unwrap_err().to_string().contains("protected"));
        let stale = batch(dir, &["parent", "first"]);
        fs::write(dir.join("first"), b"changed").unwrap();
        assert!(
            stale
                .run_with_trash(dir, &progress, |_| panic!("stale batch"))
                .is_err()
        );
        assert_eq!(progress.items.load(Relaxed), 0);
    }

    #[test]
    fn trash_batch_stops_on_cancel_error_or_change_and_reports_completed_count() {
        for mode in ["cancel", "error", "change"] {
            let root = tempdir().unwrap();
            let dir = root.path();
            for path in ["one", "two", "three"] {
                fs::write(dir.join(path), b"data").unwrap();
            }
            let progress = Progress::default();
            let result =
                batch(dir, &["one", "two", "three"]).run_with_trash(dir, &progress, |path| {
                    if name(path) == "two" && mode == "error" {
                        return Err(io::Error::other("Trash unavailable"));
                    }
                    assert_eq!(name(path), "one");
                    fs::rename(path, dir.join("recovery"))?;
                    match mode {
                        "cancel" => progress.cancel(),
                        "change" => fs::write(dir.join("two"), b"changed")?,
                        _ => {}
                    }
                    Ok(())
                });
            assert!(result.is_err());
            assert_eq!(progress.items.load(Relaxed), 1);
            assert!(
                dir.join("recovery").exists()
                    && dir.join("two").exists()
                    && dir.join("three").exists()
            );
        }
    }

    #[test]
    fn exclusive_rename_preserves_both_names_on_conflict() {
        let dir = tempdir().unwrap();
        let a = dir.path().join("source.txt");
        let b = dir.path().join("existing.txt");
        fs::write(&a, b"source").unwrap();
        fs::write(&b, b"original").unwrap();
        assert!(rename_exclusive(&a, &b).is_err());
        assert_eq!(fs::read(&a).unwrap(), b"source");
        assert_eq!(fs::read(&b).unwrap(), b"original");
        let new = dir.path().join("moved-文件.txt");
        rename_exclusive(&a, &new).unwrap();
        assert!(!a.exists());
        assert_eq!(fs::read(new).unwrap(), b"source");
    }

    #[test]
    fn failure_to_trash_leaves_both_verified_copies() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("source");
        fs::write(&path, b"data").unwrap();
        let source = Entry::read(path.clone()).unwrap();
        let target = dir.path().join("published");
        let p = Progress::default();
        let err = verified_move(&source, &target, &p, |_| {
            Err(io::Error::other("Trash unavailable"))
        })
        .unwrap_err();
        assert!(err.to_string().contains("Copy published"));
        assert_eq!(p.verified.load(Relaxed), 4);
        assert_eq!(fs::read(path).unwrap(), b"data");
        assert_eq!(fs::read(target).unwrap(), b"data");
    }

    #[test]
    fn verification_rejects_mismatched_names_contents_and_cancel() {
        let src = tempdir().unwrap();
        let dst = tempdir().unwrap();
        fs::write(src.path().join("item"), b"abc").unwrap();
        fs::write(dst.path().join("item"), b"xyz").unwrap();
        let source = Entry::read(src.path().to_owned()).unwrap();
        let p = Progress::default();
        assert!(verify_tree(&source, dst.path(), &p).is_err());
        fs::write(dst.path().join("item"), b"abc").unwrap();
        fs::write(dst.path().join("extra"), b"extra").unwrap();
        assert!(verify_tree(&source, dst.path(), &p).is_err());
        p.cancel();
        assert!(
            verified_move(&source, &dst.path().join("copy"), &p, |_| panic!(
                "unexpected removal"
            ))
            .is_err()
        );
        assert!(src.path().join("item").exists());
    }

    #[test]
    #[ignore = "set WIMS_SECOND_VOLUME to a directory on a second volume"]
    fn real_cross_volume_move_requires_confirmation_and_verifies_before_removal() {
        let root = tempdir().unwrap();
        let destination =
            tempfile::tempdir_in(std::env::var_os("WIMS_SECOND_VOLUME").unwrap()).unwrap();
        let source = root.path().join("album");
        fs::create_dir_all(source.join("folder")).unwrap();
        fs::write(source.join("folder/file.txt"), b"music").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("folder/file.txt", source.join("link")).unwrap();
        let target = destination.path().join("album");
        let p = Progress::default();
        let paste = |mode| {
            Action::Paste(
                Clipboard::new(mode, vec![Entry::read(source.clone()).unwrap()]),
                destination.path().to_owned(),
            )
        };
        let err = paste(Transfer::Move)
            .run_with_trash(root.path(), &p, |_| panic!("no confirmation"))
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::CrossesDevices);
        assert!(source.exists() && !target.exists());
        let archived = root.path().join("test-trash");
        paste(Transfer::VerifiedMove)
            .run_with_trash(root.path(), &p, |path| {
                assert_eq!(fs::read(target.join("folder/file.txt"))?, b"music");
                assert_eq!(p.verified.load(Relaxed), 5);
                #[cfg(unix)]
                assert_eq!(
                    fs::read_link(target.join("link"))?,
                    Path::new("folder/file.txt")
                );
                fs::rename(path, &archived)
            })
            .unwrap();
        assert!(archived.exists() && !source.exists());
        assert_eq!(p.items.load(Relaxed), 1);
    }
}

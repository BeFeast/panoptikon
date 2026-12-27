//! Files in directories that only this user can write.
//!
//! A path is resolved once, for the state directory. After that every access is one name
//! in an open directory, and a symbolic link is never followed. What is not a plain file
//! or directory of this user is refused and left as it is.

use std::fs::File;
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use rustix::fs::{
    linkat, mkdirat, openat, renameat, renameat_with, unlinkat, AtFlags, Dir, Mode, OFlags,
    RenameFlags, CWD,
};
use rustix::io::Errno;
use rustix::path::Arg;
use rustix::process::geteuid;

use routerd_protocol::common::Uuid;

use crate::random::new_uuid;

/// Longest file. The saved events are the largest one, with 64 MiB on the wire.
pub const MAX_FILE: u64 = 128 * 1024 * 1024;

const TEMPORARY: &str = ".tmp";

fn unexpected(message: &str) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, message)
}

fn open(parent: impl std::os::fd::AsFd, path: impl Arg, flags: OFlags) -> io::Result<File> {
    // Without NONBLOCK a FIFO would stop the process.
    let flags = flags | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    match openat(parent, path, flags, Mode::RUSR | Mode::WUSR) {
        Ok(opened) => Ok(File::from(opened)),
        Err(Errno::LOOP | Errno::NOTDIR | Errno::ISDIR | Errno::NXIO) => {
            Err(unexpected("it is a link or has the wrong type"))
        }
        Err(error) => Err(error.into()),
    }
}

/// Open a file that an operator names, to read it. It can be anywhere, belong to anybody and be
/// reached through a link, and it can be something other than a file.
pub fn open_named(path: &Path) -> io::Result<File> {
    // Without NONBLOCK a FIFO would stop the process.
    let flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC;
    Ok(File::from(openat(CWD, path, flags, Mode::empty())?))
}

/// Look at what is open, not at the name, which could be something else by now.
fn check(opened: File, is_directory: bool) -> io::Result<File> {
    check_mode(opened, is_directory, 0o022)
}

/// `closed` are the permission bits that must not be set.
fn check_mode(opened: File, is_directory: bool, closed: u32) -> io::Result<File> {
    let found = opened.metadata()?;
    let right_type = if is_directory {
        found.is_dir()
    } else {
        found.is_file()
    };
    if !right_type {
        return Err(unexpected("it has the wrong type"));
    }
    if found.uid() != geteuid().as_raw() || found.mode() & closed != 0 {
        return Err(unexpected(
            "it has to belong to this user and be closed for others",
        ));
    }
    Ok(opened)
}

/// The file that a temporary file was going to replace. `None` if the name is not one that
/// [`Directory::replace`] makes.
pub fn target_of(name: &str) -> Option<&str> {
    let (target, id) = name.strip_suffix(TEMPORARY)?.rsplit_once('.')?;
    Uuid::new(id).ok().map(|_| target)
}

/// Lets the next write of a file end at one of its steps, for the thread of the test.
#[cfg(test)]
pub(crate) mod fault {
    use std::cell::Cell;
    use std::io;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Step {
        Write,
        Sync,
        Rename,
        /// The new file or directory has its name already.
        SyncDirectory,
        /// Before a file or a directory is removed. Not a step of a write.
        Remove,
    }

    impl Step {
        /// Those of a write.
        pub const ALL: [Self; 4] = [Self::Write, Self::Sync, Self::Rename, Self::SyncDirectory];
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum How {
        /// The system call returns an error.
        Fail,
        /// The process ends and cleans nothing up. It is a panic that the test catches.
        Die,
    }

    thread_local!(static NEXT: Cell<Option<(&'static str, Step, How)>> = const { Cell::new(None) });

    pub fn set(name: &'static str, step: Step, how: How) {
        NEXT.set(Some((name, step, how)));
    }

    /// Whether the fault has happened.
    pub fn is_over() -> bool {
        NEXT.get().is_none()
    }

    pub fn reach(name: &str, step: Step) -> io::Result<()> {
        match NEXT.get() {
            Some((at, when, how)) if at == name && when == step => {
                NEXT.set(None);
                assert!(how == How::Fail, "the process ends here");
                Err(io::Error::other("the test wants an error"))
            }
            _ => Ok(()),
        }
    }
}

/// An open directory.
#[derive(Debug)]
pub struct Directory(File);

impl Directory {
    pub fn open(path: &Path) -> io::Result<Self> {
        let opened = open(CWD, path, OFlags::RDONLY | OFlags::DIRECTORY)?;
        check(opened, true).map(Self)
    }

    /// The same for a directory with a private key: nobody else may be able to look into it.
    pub fn open_private(path: &Path) -> io::Result<Self> {
        let opened = open(CWD, path, OFlags::RDONLY | OFlags::DIRECTORY)?;
        check_mode(opened, true, 0o077).map(Self)
    }

    /// A directory in this one, `None` if there is nothing with this name.
    pub fn subdirectory(&self, name: &str) -> io::Result<Option<Self>> {
        match open(&self.0, name, OFlags::RDONLY | OFlags::DIRECTORY) {
            Ok(opened) => check(opened, true).map(Self).map(Some),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Make a new directory. It is an error if there is anything with this name.
    pub fn create_subdirectory(&self, name: &str) -> io::Result<Self> {
        mkdirat(&self.0, name, Mode::RWXU)?;
        self.subdirectory(name)?
            .ok_or_else(|| ErrorKind::NotFound.into())
    }

    /// Remove a directory that has only files, durably. It may be missing.
    pub fn remove_subdirectory(&self, name: &str) -> io::Result<()> {
        let Some(directory) = self.subdirectory(name)? else {
            // It can be gone without being durable yet.
            return self.sync();
        };
        directory.remove_all()?;
        #[cfg(test)]
        fault::reach(name, fault::Step::Remove)?;
        unlinkat(&self.0, name, AtFlags::REMOVEDIR)?;
        #[cfg(test)]
        fault::reach(name, fault::Step::SyncDirectory)?;
        self.sync()
    }

    /// Remove every file durably. It is an error if there is a directory.
    pub fn remove_all(&self) -> io::Result<()> {
        let mut names = Vec::new();
        for entry in Dir::read_from(&self.0)? {
            // Also those that are not UTF-8.
            names.push(entry?.file_name().to_owned());
        }
        names.retain(|name| ![&b"."[..], b".."].contains(&name.to_bytes()));
        for name in names {
            #[cfg(test)]
            fault::reach(&name.to_string_lossy(), fault::Step::Remove)?;
            unlinkat(&self.0, &name, AtFlags::empty())?;
        }
        self.sync()
    }

    /// Whether these are the same directory, whatever their paths are.
    pub fn is(&self, other: &Self) -> io::Result<bool> {
        let (own, other) = (self.0.metadata()?, other.0.metadata()?);
        Ok((own.dev(), own.ino()) == (other.dev(), other.ino()))
    }

    /// Whether there is a file with this name that has something in it. Like for
    /// [`read_secret`](Self::read_secret), nobody else may be able to read it.
    pub fn has_secret(&self, name: &str) -> io::Result<bool> {
        match open(&self.0, name, OFlags::RDONLY) {
            Ok(file) => Ok(check_mode(file, false, 0o077)?.metadata()?.len() > 0),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// Give an entry another name, durably.
    pub fn rename(&self, from: &str, to: &str) -> io::Result<()> {
        #[cfg(test)]
        fault::reach(to, fault::Step::Rename)?;
        renameat(&self.0, from, &self.0, to)?;
        self.sync()
    }

    fn sync(&self) -> io::Result<()> {
        self.0.sync_all()
    }

    /// Open a file to hold a lock on it. It is created if it is missing.
    pub fn lock_file(&self, name: &str) -> io::Result<File> {
        check(open(&self.0, name, OFlags::WRONLY | OFlags::CREATE)?, false)
    }

    /// Replace a file in one step. It is durable when this returns. After an error the file is
    /// the old one or the new one, and the next [`read`](Self::read) makes it durable.
    pub fn replace(&self, name: &str, content: &[u8]) -> io::Result<()> {
        self.publish(name, content, |temporary| {
            Ok(renameat(&self.0, temporary, &self.0, name)?)
        })
    }

    /// Make a new file in one step. If there is anything with this name it is left as it is, also
    /// if it came a moment ago, and the error is `AlreadyExists`. Otherwise like
    /// [`replace`](Self::replace).
    pub fn create_new(&self, name: &str, content: &[u8]) -> io::Result<()> {
        self.publish(name, content, |temporary| {
            match renameat_with(&self.0, temporary, &self.0, name, RenameFlags::NOREPLACE) {
                // The kernel or the file system does not have it.
                Err(Errno::INVAL | Errno::NOSYS | Errno::OPNOTSUPP) => {
                    self.link_new(temporary, name)
                }
                result => Ok(result?),
            }
        })
    }

    /// Give a file its name with a hard link, which never replaces anything either.
    fn link_new(&self, temporary: &str, name: &str) -> io::Result<()> {
        linkat(&self.0, temporary, &self.0, name, AtFlags::empty())?;
        // The new file is complete under its name, so what is left here is no error.
        let _ = unlinkat(&self.0, temporary, AtFlags::empty());
        Ok(())
    }

    /// Write a temporary file, let `give_name` give it its name, and make that durable.
    fn publish(
        &self,
        name: &str,
        content: &[u8],
        give_name: impl FnOnce(&str) -> io::Result<()>,
    ) -> io::Result<()> {
        if content.len() as u64 > MAX_FILE {
            // Nobody could read it again.
            return Err(ErrorKind::StorageFull.into());
        }
        let temporary = format!("{name}.{}{TEMPORARY}", new_uuid());
        let new = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL;
        let mut file = open(&self.0, &temporary, new)?;
        let write = || {
            #[cfg(test)]
            fault::reach(name, fault::Step::Write)?;
            file.write_all(content)?;
            #[cfg(test)]
            fault::reach(name, fault::Step::Sync)?;
            file.sync_all()?;
            #[cfg(test)]
            fault::reach(name, fault::Step::Rename)?;
            give_name(&temporary)
        };
        if let Err(error) = write() {
            // On a full disk it would take the space that a revert needs.
            let _ = unlinkat(&self.0, &temporary, AtFlags::empty());
            return Err(error);
        }
        #[cfg(test)]
        fault::reach(name, fault::Step::SyncDirectory)?;
        self.sync()
    }

    /// Append to a file and sync it. It is created if it is missing.
    ///
    /// This writes in place, so a file with another hard link is refused: the other name
    /// can be a backup.
    pub fn append(&self, name: &str, text: &[u8]) -> io::Result<()> {
        let flags = OFlags::WRONLY | OFlags::APPEND | OFlags::CREATE;
        let mut file = check(open(&self.0, name, flags)?, false)?;
        let found = file.metadata()?;
        if found.nlink() != 1 {
            return Err(unexpected("it has another hard link"));
        }
        if found.len() + text.len() as u64 > MAX_FILE {
            return Err(ErrorKind::StorageFull.into());
        }
        file.write_all(text)?;
        file.sync_all()?;
        self.sync()
    }

    /// Remove a file durably. It may be missing.
    pub fn remove(&self, name: &str) -> io::Result<()> {
        #[cfg(test)]
        fault::reach(name, fault::Step::Remove)?;
        match unlinkat(&self.0, name, AtFlags::empty()) {
            Ok(()) | Err(Errno::NOENT) => self.sync(),
            Err(error) => Err(error.into()),
        }
    }

    /// Content of a file, `None` if there is none. What it returns is durable.
    pub fn read(&self, name: &str) -> io::Result<Option<String>> {
        self.read_closed(name, 0o022)
    }

    /// The same for a private key: nobody else may be able to read it either.
    pub fn read_secret(&self, name: &str) -> io::Result<Option<String>> {
        self.read_closed(name, 0o077)
    }

    fn read_closed(&self, name: &str, closed: u32) -> io::Result<Option<String>> {
        let file = match open(&self.0, name, OFlags::RDONLY) {
            Ok(file) => check_mode(file, false, closed)?,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                self.sync()?;
                return Ok(None);
            }
            Err(error) => return Err(error),
        };
        file.sync_all()?;
        self.sync()?;
        let mut bytes = Vec::new();
        file.take(MAX_FILE + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_FILE {
            return Err(unexpected("it is too long"));
        }
        String::from_utf8(bytes)
            .map(Some)
            .map_err(|_| unexpected("it is not UTF-8"))
    }

    /// Names of the entries that are UTF-8. The others are not from here.
    pub fn names(&self) -> io::Result<Vec<String>> {
        let mut names = Vec::new();
        for entry in Dir::read_from(&self.0)? {
            match entry?.file_name().to_str() {
                Ok("." | "..") | Err(_) => {}
                Ok(name) => names.push(name.to_owned()),
            }
        }
        Ok(names)
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{self, OpenOptions, Permissions};
    use std::os::unix::fs::{symlink, PermissionsExt};
    use std::process::Command;

    use super::*;

    #[test]
    fn a_link_is_refused_and_its_target_stays() {
        let place = tempfile::tempdir().unwrap();
        let path = |name: &str| place.path().join(name);
        fs::create_dir(path("state")).unwrap();
        fs::write(path("precious"), "precious").unwrap();
        for name in ["state/file", "state/file.tmp"] {
            symlink(path("precious"), path(name)).unwrap();
        }
        let directory = Directory::open(&path("state")).unwrap();
        for refused in [
            directory.read("file").map(drop),
            directory.append("file", b"x"),
            directory.lock_file("file").map(drop),
            directory.subdirectory("file").map(drop),
        ] {
            assert_eq!(refused.unwrap_err().kind(), ErrorKind::InvalidData);
        }
        // This replaces the link and not what it points to.
        directory.replace("file", b"new").unwrap();
        assert_eq!(directory.read("file").unwrap().as_deref(), Some("new"));
        assert_eq!(fs::read_to_string(path("precious")).unwrap(), "precious");
        assert!(path("state/file.tmp").is_symlink());

        symlink(path("state"), path("link")).unwrap();
        for open in [Directory::open, Directory::open_private] {
            assert!(open(&path("link")).is_err());
            assert!(open(&path("precious")).is_err());
        }
    }

    #[test]
    fn other_types_and_open_modes_are_refused() {
        let place = tempfile::tempdir().unwrap();
        let path = |name: &str| place.path().join(name);
        let directory = Directory::open(place.path()).unwrap();
        fs::create_dir(path("directory")).unwrap();
        let made = Command::new("mkfifo").arg(path("fifo")).status().unwrap();
        assert!(made.success());
        fs::write(path("shared"), "x").unwrap();
        fs::set_permissions(path("shared"), Permissions::from_mode(0o666)).unwrap();
        for name in ["directory", "fifo", "shared"] {
            assert!(directory.read(name).is_err(), "{name}");
            assert!(directory.append(name, b"x").is_err(), "{name}");
            assert!(directory.lock_file(name).is_err(), "{name}");
        }
        assert_eq!(fs::read_to_string(path("shared")).unwrap(), "x");
        fs::set_permissions(path("directory"), Permissions::from_mode(0o777)).unwrap();
        assert!(directory.subdirectory("directory").is_err());
        assert!(directory.create_subdirectory("directory").is_err());
    }

    #[test]
    fn a_new_file_never_replaces_anything() {
        let place = tempfile::tempdir().unwrap();
        let path = |name: &str| place.path().join(name);
        let directory = Directory::open(place.path()).unwrap();
        directory.create_new("new", b"first").unwrap();
        let mode = fs::metadata(path("new")).unwrap().mode();
        assert_eq!(mode & 0o777, 0o600);
        symlink("nowhere", path("link")).unwrap();
        fs::create_dir(path("directory")).unwrap();
        for name in ["new", "link", "directory"] {
            let error = directory.create_new(name, b"second").unwrap_err();
            assert_eq!(error.kind(), ErrorKind::AlreadyExists, "{name}");
        }
        assert_eq!(fs::read_to_string(path("new")).unwrap(), "first");
        assert!(path("link").is_symlink());

        // The way for a file system without the flag.
        fs::write(path("temporary"), "second").unwrap();
        let error = directory.link_new("temporary", "new").unwrap_err();
        assert_eq!(error.kind(), ErrorKind::AlreadyExists);
        assert_eq!(fs::read_to_string(path("new")).unwrap(), "first");
        directory.link_new("temporary", "other").unwrap();
        assert_eq!(fs::read_to_string(path("other")).unwrap(), "second");
        let mut names = directory.names().unwrap();
        names.sort();
        assert_eq!(names, ["directory", "link", "new", "other"]);
    }

    #[test]
    fn one_of_many_makes_a_new_file() {
        let place = tempfile::tempdir().unwrap();
        for round in 0..20 {
            let name = format!("file-{round}");
            let made: Vec<String> = std::thread::scope(|scope| {
                let writers: Vec<_> = (0..8)
                    .map(|writer| {
                        let (name, place) = (&name, place.path());
                        scope.spawn(move || {
                            let content = format!("writer {writer}");
                            let directory = Directory::open(place).unwrap();
                            let made = directory.create_new(name, content.as_bytes());
                            made.is_ok().then_some(content)
                        })
                    })
                    .collect();
                let results = writers.into_iter().map(|writer| writer.join().unwrap());
                results.flatten().collect()
            });
            let found = fs::read_to_string(place.path().join(&name)).unwrap();
            assert_eq!(made, [found]);
        }
        assert_eq!(fs::read_dir(place.path()).unwrap().count(), 20);
    }

    #[test]
    fn a_removed_directory_is_durable_or_an_error() {
        let place = tempfile::tempdir().unwrap();
        let directory = Directory::open(place.path()).unwrap();
        let inner = directory.create_subdirectory("inner").unwrap();
        inner.replace("file", b"x").unwrap();
        fault::set("inner", fault::Step::SyncDirectory, fault::How::Fail);
        assert!(directory.remove_subdirectory("inner").is_err());
        assert!(fault::is_over());
        assert!(!place.path().join("inner").exists());
        directory.remove_subdirectory("inner").unwrap();
    }

    #[test]
    fn a_secret_that_others_can_read_is_refused() {
        let place = tempfile::tempdir().unwrap();
        let directory = Directory::open(place.path()).unwrap();
        assert_eq!(directory.read_secret("key").unwrap(), None);
        directory.replace("key", b"secret").unwrap();
        let read = || directory.read_secret("key");
        assert_eq!(read().unwrap().as_deref(), Some("secret"));
        for mode in [0o640, 0o604] {
            let mode = Permissions::from_mode(mode);
            fs::set_permissions(place.path().join("key"), mode).unwrap();
            assert!(read().is_err());
            assert!(directory.read("key").is_ok());
        }
        for (mode, is_private) in [(0o700, true), (0o710, false), (0o705, false)] {
            fs::set_permissions(place.path(), Permissions::from_mode(mode)).unwrap();
            let opened = Directory::open_private(place.path());
            assert_eq!(opened.is_ok(), is_private, "{mode:o}");
            assert!(Directory::open(place.path()).is_ok());
        }
    }

    #[test]
    fn a_file_with_another_hard_link_is_not_written_in_place() {
        let place = tempfile::tempdir().unwrap();
        let path = |name: &str| place.path().join(name);
        let directory = Directory::open(place.path()).unwrap();
        directory.append("journal", b"old").unwrap();
        fs::hard_link(path("journal"), path("backup")).unwrap();
        let inode = fs::metadata(path("backup")).unwrap().ino();

        let refused = directory.append("journal", b"new").unwrap_err();
        assert_eq!(refused.kind(), ErrorKind::InvalidData);
        assert_eq!(fs::read_to_string(path("backup")).unwrap(), "old");

        // This makes a new file, so the backup keeps the old one.
        directory.replace("journal", b"new").unwrap();
        directory.append("journal", b"er").unwrap();
        assert_eq!(fs::read_to_string(path("journal")).unwrap(), "newer");
        assert_eq!(fs::read_to_string(path("backup")).unwrap(), "old");
        assert_eq!(fs::metadata(path("backup")).unwrap().ino(), inode);
    }

    #[test]
    fn a_file_that_is_too_long_is_not_read_or_written() {
        let place = tempfile::tempdir().unwrap();
        let directory = Directory::open(place.path()).unwrap();
        directory.replace("long", b"x").unwrap();
        let file = OpenOptions::new()
            .write(true)
            .open(place.path().join("long"))
            .unwrap();
        // Sparse, so it needs no space.
        file.set_len(MAX_FILE).unwrap();
        let full = directory.append("long", b"x").unwrap_err();
        assert_eq!(full.kind(), ErrorKind::StorageFull);
        file.set_len(MAX_FILE + 1).unwrap();
        let long = directory.read("long").unwrap_err();
        assert_eq!(long.kind(), ErrorKind::InvalidData);
    }

    #[test]
    fn temporary_files_are_told_from_others() {
        let own = format!("gen-1.document.{}.tmp", new_uuid());
        assert_eq!(target_of(&own), Some("gen-1.document"));
        assert_eq!(target_of("head.tmp"), None);
        assert_eq!(target_of("notes.old.tmp"), None);

        let place = tempfile::tempdir().unwrap();
        let directory = Directory::open(place.path()).unwrap();
        // A directory cannot be replaced, and nothing is left behind.
        directory.create_subdirectory("directory").unwrap();
        assert!(directory.replace("directory", b"x").is_err());
        assert_eq!(directory.names().unwrap(), ["directory"]);
    }
}

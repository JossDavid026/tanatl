//! Evidence captured at selection time. Opening directories one component at a time
//! also works on kernels without openat2. Mount IDs are scoped to one boot.
use rustix::fs::{openat, statx, AtFlags, Mode, OFlags, StatxFlags};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io,
    path::{Component, Path, PathBuf},
};

pub(crate) fn folder(path: &Path) -> io::Result<File> {
    let relative = path.strip_prefix("/").map_err(io::Error::other)?;
    if relative
        .components()
        .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(io::Error::other("Ruta de directorio no válida"));
    }
    crate::search::open_subdirectory(&crate::search::open_directory(Path::new("/"))?, relative)
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Identity {
    device: (u32, u32),
    inode: u64,
    kind: u16,
    bytes: u64,
    modified: (i64, u32),
    changed: (i64, u32),
    birth: Option<(i64, u32)>,
    mount: u64,
    unique_mount: bool,
    filesystem: u64,
}
impl Identity {
    pub(crate) fn fd(fd: &File) -> io::Result<Self> {
        // Linux 6.8 exposes a boot-wide mount ID which cannot be recycled.
        let unique = StatxFlags::from_bits_retain(0x4000);
        let required = StatxFlags::TYPE
            | StatxFlags::SIZE
            | StatxFlags::MTIME
            | StatxFlags::CTIME
            | StatxFlags::INO;
        let flags = required | StatxFlags::BTIME | StatxFlags::MNT_ID;
        let s = statx(fd, "", AtFlags::EMPTY_PATH, flags | unique)
            .or_else(|_| statx(fd, "", AtFlags::EMPTY_PATH, flags))?;
        let mask = StatxFlags::from_bits_retain(s.stx_mask);
        if !mask.contains(required) || !mask.intersects(unique | StatxFlags::MNT_ID) {
            return Err(io::Error::other(
                "El volumen no acredita la identidad de la entrada",
            ));
        }
        let time = |v: rustix::fs::StatxTimestamp| (v.tv_sec, v.tv_nsec);
        Ok(Self {
            device: (s.stx_dev_major, s.stx_dev_minor),
            inode: s.stx_ino,
            kind: s.stx_mode & 0o170000,
            bytes: s.stx_size,
            modified: time(s.stx_mtime),
            changed: time(s.stx_ctime),
            birth: mask.contains(StatxFlags::BTIME).then(|| time(s.stx_btime)),
            mount: s.stx_mnt_id,
            unique_mount: mask.contains(unique),
            filesystem: rustix::fs::fstatfs(fd)?.f_type as u64,
        })
    }
    pub(crate) fn at(parent: &File, name: &std::ffi::OsStr) -> io::Result<Self> {
        let fd = File::from(openat(
            parent,
            name,
            OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )?);
        Self::fd(&fd)
    }
    fn local(&self) -> bool {
        // ext2/3/4, XFS, Btrfs and tmpfs. Unknown/remote filesystems need review.
        matches!(
            self.filesystem,
            0xef53 | 0x58465342 | 0x9123683e | 0x01021994
        )
    }
    pub(crate) fn same_directory_inode(&self, other: &Self) -> bool {
        self.kind == 0o040000
            && other.kind == self.kind
            && self.device == other.device
            && self.inode == other.inode
    }
    pub(crate) fn object(&self, other: &Self) -> bool {
        self.device == other.device
            && self.inode == other.inode
            && self.kind == other.kind
            && self.birth == other.birth
            && self.mount == other.mount
            && self.unique_mount == other.unique_mount
            && self.filesystem == other.filesystem
    }
    pub(crate) fn matches_stat(&self, m: &fs::Metadata) -> bool {
        use std::os::unix::fs::MetadataExt;
        self.inode == m.ino()
            && (rustix::fs::makedev(self.device.0, self.device.1) == m.dev())
            && u32::from(self.kind) == (m.mode() & 0o170000)
            && self.bytes == m.len()
            && self.modified == (m.mtime(), m.mtime_nsec() as u32)
            && self.changed == (m.ctime(), m.ctime_nsec() as u32)
    }
    pub(crate) fn directory_matches(&self, other: &Self) -> bool {
        self.kind == 0o040000 && self.object(other)
    }
    pub(crate) fn regular_local(&self) -> bool {
        self.local() && self.kind == 0o100000
    }
    pub(crate) fn recoverable(&self) -> bool {
        self.local() && self.unique_mount && self.birth.is_some()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Selection {
    pub(crate) parent: Identity,
    pub(crate) entry: Identity,
}
impl Selection {
    pub(crate) fn read(path: &Path) -> io::Result<Self> {
        let parent = folder(
            path.parent()
                .ok_or_else(|| io::Error::other("Origen sin directorio"))?,
        )?;
        Self::at(
            &parent,
            path.file_name()
                .ok_or_else(|| io::Error::other("Origen sin nombre"))?,
        )
    }
    pub(crate) fn at(parent: &File, name: &std::ffi::OsStr) -> io::Result<Self> {
        Ok(Self {
            parent: Identity::fd(parent)?,
            entry: Identity::at(parent, name)?,
        })
    }
    pub(crate) fn agrees(&self, other: &Self) -> bool {
        self.parent.directory_matches(&other.parent) && self.entry == other.entry
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Phase {
    Prepared,
    Running,
    TemporaryCreated,
    ContentVerified,
    DestinationPublished,
    SourceRemoved,
    Completed,
    Interrupted,
    Conflict,
    NeedsIntervention,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Item {
    pub(crate) selection: Selection,
    pub(crate) phase: Phase,
    #[serde(default)]
    transitions: Vec<(Phase, i64)>,
    #[serde(default)]
    pub(crate) stage_identity: Option<Identity>,
    pub(crate) stage: Option<PathBuf>,
    #[serde(default)]
    pub(crate) retention: Option<PathBuf>,
    pub(crate) proof: Option<Identity>,
    pub(crate) digest: Option<[u8; 32]>,
    pub(crate) target: Option<PathBuf>,
}
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Ledger {
    #[serde(default)]
    pub(crate) rule: Option<crate::automation::Run>,
    pub(crate) boot: String,
    pub(crate) destination: Identity,
    pub(crate) items: BTreeMap<PathBuf, Item>,
}
pub(crate) fn boot() -> io::Result<String> {
    fs::read_to_string("/proc/sys/kernel/random/boot_id").map(|s| s.trim().to_owned())
}
impl Ledger {
    pub(crate) fn prepare(sources: &[PathBuf], destination: &Path) -> io::Result<Self> {
        let selection = sources
            .iter()
            .map(|path| Ok((path.clone(), Selection::read(path)?)))
            .collect::<io::Result<_>>()?;
        Ok(Self::selection(
            selection,
            Identity::fd(&folder(destination)?)?,
            boot()?,
        ))
    }
    pub(crate) fn selection(
        selection: BTreeMap<PathBuf, Selection>,
        destination: Identity,
        boot: String,
    ) -> Self {
        let items = selection
            .into_iter()
            .map(|(path, selection)| {
                (
                    path,
                    Item {
                        selection,
                        phase: Phase::Prepared,
                        transitions: vec![(Phase::Prepared, chrono::Utc::now().timestamp_millis())],
                        stage_identity: None,
                        stage: None,
                        retention: None,
                        proof: None,
                        digest: None,
                        target: None,
                    },
                )
            })
            .collect();
        Self {
            items,
            destination,
            boot,
            rule: None,
        }
    }
}

pub(crate) enum Event<'a> {
    Opened(&'a File, &'a File),
    Stage(&'a Path),
    Verified {
        source: &'a fs::Metadata,
        payload: Option<&'a Path>,
        digest: Option<[u8; 32]>,
        new_name: bool,
    },
    Published(&'a Path),
    Retiring(&'a Path),
    Removed,
}
pub(crate) type Observer<'a> = dyn for<'e> FnMut(Event<'e>) -> io::Result<()> + 'a;
pub(crate) fn digest(
    file: &mut File,
    mut check: impl FnMut() -> io::Result<()>,
) -> io::Result<[u8; 32]> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let mut hash = Sha256::new();
    let mut buf = [0; 65536];
    loop {
        check()?;
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    Ok(hash.finalize().into())
}
impl Item {
    pub(crate) fn transition(&mut self, phase: Phase) {
        self.phase = phase;
        if self.transitions.last().is_none_or(|v| v.0 != phase) {
            if self.transitions.len() >= 64 {
                self.transitions.remove(1);
            }
            self.transitions
                .push((phase, chrono::Utc::now().timestamp_millis()));
        }
    }
    // A hard link in the private stage is an independent witness after rename.
    // It pins the inode throughout the gap; an equal hash alone cannot attribute a file.
    pub(crate) fn recognizes(
        &self,
        parent: &File,
        check: impl FnMut() -> io::Result<()>,
    ) -> io::Result<bool> {
        let (Some(target), Some(stage), Some(proof), Some(hash)) =
            (&self.target, &self.stage, &self.proof, self.digest)
        else {
            return Ok(false);
        };
        let single = |p: &Path| p.file_name().is_some_and(|n| p == Path::new(n));
        if !single(stage)
            || !single(target)
            || !stage.to_string_lossy().starts_with(".fluent-transfer-")
        {
            return Ok(false);
        }
        let stage = crate::search::open_subdirectory(parent, stage)?;
        let Some(id) = self.stage_identity.as_ref() else {
            return Ok(false);
        };
        if !id.directory_matches(&Identity::fd(&stage)?)
            || !Identity::at(&stage, "payload".as_ref())
                .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
        {
            return Ok(false);
        }
        let witness = Identity::at(&stage, ".tanatl-witness".as_ref())?;
        let mut file = File::from(openat(
            parent,
            target,
            OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
            Mode::empty(),
        )?);
        let before = Identity::fd(&file)?;
        Ok(before.regular_local()
            && before.object(proof)
            && before == witness
            && before.bytes == proof.bytes
            && before.modified == proof.modified
            && digest(&mut file, check)? == hash
            && Identity::fd(&file)? == before
            && Identity::at(parent, target.as_os_str())? == before)
    }
}

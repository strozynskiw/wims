//! File identity and filesystem allocation. Shared links have one allocation.
//! Filesystems can report the same cloned extent for different identities.
use std::fs::Metadata;
use std::path::Path;

pub type FileId = (u64, u64);

#[derive(Default)]
pub struct Storage {
    pub id: Option<FileId>,
    pub allocated: Option<u64>,
    pub links: u64,
}

#[cfg(unix)]
pub fn inspect(_path: &Path, metadata: &Metadata) -> Storage {
    use std::os::unix::fs::MetadataExt;
    Storage {
        id: Some((metadata.dev(), metadata.ino())),
        allocated: metadata.blocks().checked_mul(512),
        links: metadata.nlink(),
    }
}

#[cfg(windows)]
pub fn inspect(path: &Path, _metadata: &Metadata) -> Storage {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_STANDARD_INFO, FileStandardInfo, GetFileInformationByHandle,
        GetFileInformationByHandleEx,
    };
    let Ok(file) = std::fs::OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
    else {
        return Storage::default();
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    let mut standard = FILE_STANDARD_INFO::default();
    // SAFETY: file owns the live handle and both output buffers have the
    // native Win32 layout. Only successful calls contribute measurements.
    let id = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) };
    let alloc = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileStandardInfo,
            (&raw mut standard).cast(),
            size_of::<FILE_STANDARD_INFO>() as u32,
        )
    };
    let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    Storage {
        id: (id != 0 && index != 0).then_some((info.dwVolumeSerialNumber.into(), index)),
        allocated: (alloc != 0)
            .then(|| u64::try_from(standard.AllocationSize).ok())
            .flatten(),
        links: u64::from(info.nNumberOfLinks),
    }
}

#[cfg(not(any(unix, windows)))]
pub fn inspect(_path: &Path, _metadata: &Metadata) -> Storage {
    Storage::default()
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn available(dir: &Path) -> Option<u64> {
    let fs = rustix::fs::statvfs(dir).ok()?;
    let unit = if fs.f_frsize == 0 {
        fs.f_bsize
    } else {
        fs.f_frsize
    };
    fs.f_bavail.checked_mul(unit)
}

#[cfg(windows)]
pub fn available(dir: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let path: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
    let mut free = 0;
    // SAFETY: path is a canonical, NUL-terminated directory. The two
    // unrequested output arguments are optional.
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            path.as_ptr(),
            &mut free,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(free)
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
pub fn available(_dir: &Path) -> Option<u64> {
    None
}

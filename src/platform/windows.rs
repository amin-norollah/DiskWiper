//! Windows platform back-end (hand-written Win32 FFI, no external crates).
//!
//! Implements volume enumeration, free-space queries, HDD/SSD detection (via the
//! seek-penalty storage property), direct/unbuffered fill-file I/O, CSPRNG
//! seeding (BCrypt), best-effort TRIM (retrim via `defrag /L`), and a Ctrl+C
//! handler.
//!
//! ## Safety
//!
//! All `unsafe` here is FFI. Buffers passed to Win32 are sized explicitly and
//! outlive each call. `WindowsFillFile` owns a single `HANDLE` used by exactly
//! one thread, so its `Send` impl is sound.
#![allow(non_snake_case)]

use core::ffi::c_void;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use crate::error::{Error, Result};
use crate::model::{DriveKind, FsType, MediaType, Volume};
use crate::platform::{FillFile, Platform};

// ---------------------------------------------------------------------------
// Win32 types and constants
// ---------------------------------------------------------------------------

type HANDLE = *mut c_void;
type BOOL = i32;

const GENERIC_WRITE: u32 = 0x4000_0000;
const FILE_SHARE_NONE: u32 = 0x0000_0000;
const FILE_SHARE_READ: u32 = 0x0000_0001;
const FILE_SHARE_WRITE: u32 = 0x0000_0002;
const OPEN_EXISTING: u32 = 3;
const CREATE_ALWAYS: u32 = 2;

const FILE_ATTRIBUTE_NORMAL: u32 = 0x0000_0080;
const FILE_FLAG_WRITE_THROUGH: u32 = 0x8000_0000;
const FILE_FLAG_NO_BUFFERING: u32 = 0x2000_0000;
const FILE_FLAG_SEQUENTIAL_SCAN: u32 = 0x0800_0000;

const DRIVE_UNKNOWN: u32 = 0;
const DRIVE_NO_ROOT_DIR: u32 = 1;
const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;
const DRIVE_REMOTE: u32 = 4;
const DRIVE_CDROM: u32 = 5;
const DRIVE_RAMDISK: u32 = 6;

const FILE_READ_ONLY_VOLUME: u32 = 0x0008_0000;

const ERROR_DISK_FULL: u32 = 112;
const ERROR_HANDLE_DISK_FULL: u32 = 39;
const ERROR_ACCESS_DENIED: u32 = 5;

const IOCTL_STORAGE_QUERY_PROPERTY: u32 = 0x002d_1400;
const STORAGE_DEVICE_SEEK_PENALTY_PROPERTY: u32 = 7;
const PROPERTY_STANDARD_QUERY: u32 = 0;

const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;

#[repr(C)]
struct StoragePropertyQuery {
    property_id: u32,
    query_type: u32,
    additional: [u8; 1],
}

#[repr(C)]
struct DeviceSeekPenaltyDescriptor {
    version: u32,
    size: u32,
    incurs_seek_penalty: u8, // BOOLEAN
}

#[link(name = "kernel32")]
extern "system" {
    fn GetLogicalDriveStringsW(nBufferLength: u32, lpBuffer: *mut u16) -> u32;
    fn GetDriveTypeW(lpRootPathName: *const u16) -> u32;
    fn GetVolumeInformationW(
        lpRootPathName: *const u16,
        lpVolumeNameBuffer: *mut u16,
        nVolumeNameSize: u32,
        lpVolumeSerialNumber: *mut u32,
        lpMaximumComponentLength: *mut u32,
        lpFileSystemFlags: *mut u32,
        lpFileSystemNameBuffer: *mut u16,
        nFileSystemNameSize: u32,
    ) -> BOOL;
    fn GetDiskFreeSpaceExW(
        lpDirectoryName: *const u16,
        lpFreeBytesAvailableToCaller: *mut u64,
        lpTotalNumberOfBytes: *mut u64,
        lpTotalNumberOfFreeBytes: *mut u64,
    ) -> BOOL;
    fn GetDiskFreeSpaceW(
        lpRootPathName: *const u16,
        lpSectorsPerCluster: *mut u32,
        lpBytesPerSector: *mut u32,
        lpNumberOfFreeClusters: *mut u32,
        lpTotalNumberOfClusters: *mut u32,
    ) -> BOOL;
    fn CreateFileW(
        lpFileName: *const u16,
        dwDesiredAccess: u32,
        dwShareMode: u32,
        lpSecurityAttributes: *mut c_void,
        dwCreationDisposition: u32,
        dwFlagsAndAttributes: u32,
        hTemplateFile: HANDLE,
    ) -> HANDLE;
    fn WriteFile(
        hFile: HANDLE,
        lpBuffer: *const c_void,
        nNumberOfBytesToWrite: u32,
        lpNumberOfBytesWritten: *mut u32,
        lpOverlapped: *mut c_void,
    ) -> BOOL;
    fn FlushFileBuffers(hFile: HANDLE) -> BOOL;
    fn CloseHandle(hObject: HANDLE) -> BOOL;
    fn DeviceIoControl(
        hDevice: HANDLE,
        dwIoControlCode: u32,
        lpInBuffer: *mut c_void,
        nInBufferSize: u32,
        lpOutBuffer: *mut c_void,
        nOutBufferSize: u32,
        lpBytesReturned: *mut u32,
        lpOverlapped: *mut c_void,
    ) -> BOOL;
    fn GetWindowsDirectoryW(lpBuffer: *mut u16, uSize: u32) -> u32;
    fn GetLastError() -> u32;
    fn SetConsoleCtrlHandler(
        HandlerRoutine: Option<unsafe extern "system" fn(u32) -> BOOL>,
        Add: BOOL,
    ) -> BOOL;
    fn GetConsoleProcessList(lpdwProcessList: *mut u32, dwProcessCount: u32) -> u32;
}

#[link(name = "bcrypt")]
extern "system" {
    fn BCryptGenRandom(
        hAlgorithm: *mut c_void,
        pbBuffer: *mut u8,
        cbBuffer: u32,
        dwFlags: u32,
    ) -> i32; // NTSTATUS
}

fn invalid_handle() -> HANDLE {
    usize::MAX as HANDLE
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn wide_to_string(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

// ---------------------------------------------------------------------------
// CSPRNG seeding
// ---------------------------------------------------------------------------

/// Fill `buf` with randomness from the system-preferred CSPRNG.
pub fn bcrypt_gen_random(buf: &mut [u8]) -> Result<()> {
    if buf.is_empty() {
        return Ok(());
    }
    let status = unsafe {
        BCryptGenRandom(
            std::ptr::null_mut(),
            buf.as_mut_ptr(),
            buf.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status == 0 {
        Ok(())
    } else {
        Err(Error::platform("BCryptGenRandom", Some(status as u32)))
    }
}

// ---------------------------------------------------------------------------
// Ctrl+C handling
// ---------------------------------------------------------------------------

static CANCEL_FLAG: OnceLock<Arc<AtomicBool>> = OnceLock::new();

unsafe extern "system" fn ctrl_handler(_ctrl_type: u32) -> BOOL {
    if let Some(flag) = CANCEL_FLAG.get() {
        flag.store(true, Ordering::SeqCst);
        1 // TRUE: handled; suppress default termination so we can clean up
    } else {
        0
    }
}

/// Returns true if this process is the *only* one attached to its console; the
/// tell-tale sign it was double-clicked from Explorer (which spawns a fresh
/// console just for us) rather than launched from an existing shell. Used to
/// decide whether to pause on exit so the output stays readable.
pub fn launched_standalone() -> bool {
    let mut buf = [0u32; 4];
    let n = unsafe { GetConsoleProcessList(buf.as_mut_ptr(), buf.len() as u32) };
    // n == 0 means the call failed (no console); n == 1 means only us.
    n <= 1
}

/// Install a console control handler that sets `flag` on Ctrl+C / close, so the
/// engine can cancel gracefully and clean up temp files.
pub fn install_ctrl_c_handler(flag: Arc<AtomicBool>) {
    let _ = CANCEL_FLAG.set(flag);
    unsafe {
        SetConsoleCtrlHandler(Some(ctrl_handler), 1);
    }
}

// ---------------------------------------------------------------------------
// Platform implementation
// ---------------------------------------------------------------------------

pub struct WindowsPlatform;

impl WindowsPlatform {
    pub fn new() -> Self {
        WindowsPlatform
    }

    /// Drive letter (e.g. 'C') of the Windows system directory, if determinable.
    fn system_drive_letter() -> Option<char> {
        let mut buf = [0u16; 260];
        let n = unsafe { GetWindowsDirectoryW(buf.as_mut_ptr(), buf.len() as u32) };
        if n == 0 {
            return None;
        }
        wide_to_string(&buf[..n as usize]).chars().next()
    }

    /// Detect HDD vs SSD for the volume identified by `letter` via the storage
    /// seek-penalty property. Returns `Unknown` if the query is unavailable
    /// (common without admin rights or on virtual/network devices).
    fn detect_media(letter: char) -> MediaType {
        let path = to_wide(&format!("\\\\.\\{letter}:"));
        let handle = unsafe {
            CreateFileW(
                path.as_ptr(),
                0, // query only; no access rights required
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null_mut(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            )
        };
        if handle == invalid_handle() {
            return MediaType::Unknown;
        }
        let mut query = StoragePropertyQuery {
            property_id: STORAGE_DEVICE_SEEK_PENALTY_PROPERTY,
            query_type: PROPERTY_STANDARD_QUERY,
            additional: [0u8; 1],
        };
        let mut desc = DeviceSeekPenaltyDescriptor { version: 0, size: 0, incurs_seek_penalty: 0 };
        let mut returned: u32 = 0;
        let ok = unsafe {
            DeviceIoControl(
                handle,
                IOCTL_STORAGE_QUERY_PROPERTY,
                &mut query as *mut _ as *mut c_void,
                std::mem::size_of::<StoragePropertyQuery>() as u32,
                &mut desc as *mut _ as *mut c_void,
                std::mem::size_of::<DeviceSeekPenaltyDescriptor>() as u32,
                &mut returned,
                std::ptr::null_mut(),
            )
        };
        unsafe { CloseHandle(handle) };
        if ok == 0 || returned == 0 {
            MediaType::Unknown
        } else if desc.incurs_seek_penalty != 0 {
            MediaType::Hdd
        } else {
            MediaType::Ssd
        }
    }

    fn drive_kind(root_w: &[u16]) -> DriveKind {
        match unsafe { GetDriveTypeW(root_w.as_ptr()) } {
            DRIVE_REMOVABLE => DriveKind::Removable,
            DRIVE_FIXED => DriveKind::Fixed,
            DRIVE_REMOTE => DriveKind::Network,
            DRIVE_CDROM => DriveKind::CdRom,
            DRIVE_RAMDISK => DriveKind::RamDisk,
            DRIVE_UNKNOWN | DRIVE_NO_ROOT_DIR => DriveKind::Unknown,
            _ => DriveKind::Unknown,
        }
    }
}

impl Default for WindowsPlatform {
    fn default() -> Self {
        Self::new()
    }
}

impl Platform for WindowsPlatform {
    fn name(&self) -> &'static str {
        "windows"
    }

    fn enumerate_volumes(&self) -> Result<Vec<Volume>> {
        let mut buf = [0u16; 1024];
        let len = unsafe { GetLogicalDriveStringsW(buf.len() as u32, buf.as_mut_ptr()) };
        if len == 0 {
            return Err(Error::platform("GetLogicalDriveStringsW", Some(unsafe { GetLastError() })));
        }
        let sys_letter = Self::system_drive_letter();

        let mut volumes = Vec::new();
        // The buffer is a sequence of nul-terminated root strings ("C:\\\0D:\\\0\0").
        for root in buf[..len as usize].split(|&c| c == 0).filter(|s| !s.is_empty()) {
            let root_w: Vec<u16> = root.iter().copied().chain(std::iter::once(0)).collect();
            let root_str = wide_to_string(root);
            let kind = Self::drive_kind(&root_w);

            // Skip devices with no media / not ready to avoid blocking dialogs.
            if kind == DriveKind::CdRom || kind == DriveKind::Unknown {
                // Still list them but with zero space; they are not wipeable.
            }

            let mut label_buf = [0u16; 256];
            let mut fs_buf = [0u16; 64];
            let mut fs_flags: u32 = 0;
            let vi_ok = unsafe {
                GetVolumeInformationW(
                    root_w.as_ptr(),
                    label_buf.as_mut_ptr(),
                    label_buf.len() as u32,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    &mut fs_flags,
                    fs_buf.as_mut_ptr(),
                    fs_buf.len() as u32,
                )
            };
            let (label, fs_name) = if vi_ok != 0 {
                (wide_to_string(&label_buf), wide_to_string(&fs_buf))
            } else {
                (String::new(), String::new())
            };

            let mut free_caller: u64 = 0;
            let mut total: u64 = 0;
            let mut total_free: u64 = 0;
            let space_ok = unsafe {
                GetDiskFreeSpaceExW(root_w.as_ptr(), &mut free_caller, &mut total, &mut total_free)
            };
            if space_ok == 0 {
                // Not ready / no media: record zeros and continue.
                free_caller = 0;
                total = 0;
            }

            let mut sectors_per_cluster: u32 = 0;
            let mut bytes_per_sector: u32 = 0;
            let mut free_clusters: u32 = 0;
            let mut total_clusters: u32 = 0;
            let sec_ok = unsafe {
                GetDiskFreeSpaceW(
                    root_w.as_ptr(),
                    &mut sectors_per_cluster,
                    &mut bytes_per_sector,
                    &mut free_clusters,
                    &mut total_clusters,
                )
            };
            if sec_ok == 0 || bytes_per_sector == 0 {
                bytes_per_sector = 512;
            }

            let letter = root_str.chars().next().unwrap_or('?').to_ascii_uppercase();
            let media = if kind == DriveKind::Fixed || kind == DriveKind::Removable {
                Self::detect_media(letter)
            } else {
                MediaType::Unknown
            };

            let is_system = sys_letter.map(|s| s.to_ascii_uppercase() == letter).unwrap_or(false);
            let is_readonly = (fs_flags & FILE_READ_ONLY_VOLUME) != 0;

            volumes.push(Volume {
                id: root_str.clone(),
                mount_point: root_str,
                label,
                fs: FsType::parse(&fs_name),
                fs_name,
                media,
                kind,
                total_bytes: total,
                free_bytes: free_caller,
                bytes_per_sector,
                is_system,
                is_boot: is_system, // On Windows the boot volume is typically the system volume.
                is_readonly,
                encrypted: None, // BitLocker probing is deferred (requires elevation / manage-bde).
            });
        }
        Ok(volumes)
    }

    fn free_space(&self, path: &Path) -> Result<u64> {
        let p = path.to_string_lossy();
        let w = to_wide(&p);
        let mut free_caller: u64 = 0;
        let mut total: u64 = 0;
        let mut total_free: u64 = 0;
        let ok = unsafe {
            GetDiskFreeSpaceExW(w.as_ptr(), &mut free_caller, &mut total, &mut total_free)
        };
        if ok == 0 {
            Err(Error::platform("GetDiskFreeSpaceExW", Some(unsafe { GetLastError() })))
        } else {
            Ok(free_caller)
        }
    }

    fn create_fill_file(&self, path: &Path, _sector: u32, direct: bool) -> Result<Box<dyn FillFile>> {
        let w = to_wide(&path.to_string_lossy());

        let try_open = |flags: u32| -> HANDLE {
            unsafe {
                CreateFileW(
                    w.as_ptr(),
                    GENERIC_WRITE,
                    FILE_SHARE_NONE,
                    std::ptr::null_mut(),
                    CREATE_ALWAYS,
                    flags,
                    std::ptr::null_mut(),
                )
            }
        };

        let (mut handle, mut used_direct) = if direct {
            let flags = FILE_ATTRIBUTE_NORMAL | FILE_FLAG_NO_BUFFERING | FILE_FLAG_WRITE_THROUGH;
            (try_open(flags), true)
        } else {
            (invalid_handle(), false)
        };

        // Fall back to buffered write-through if direct/unbuffered open failed.
        if handle == invalid_handle() {
            let flags = FILE_ATTRIBUTE_NORMAL | FILE_FLAG_WRITE_THROUGH | FILE_FLAG_SEQUENTIAL_SCAN;
            handle = try_open(flags);
            used_direct = false;
        }

        if handle == invalid_handle() {
            let code = unsafe { GetLastError() };
            if code == ERROR_ACCESS_DENIED {
                return Err(Error::PermissionDenied(format!(
                    "cannot create fill file at {} (os code {code})",
                    path.display()
                )));
            }
            return Err(Error::platform("CreateFileW(fill)", Some(code)));
        }

        Ok(Box::new(WindowsFillFile { handle, direct: used_direct }))
    }

    fn trim(&self, volume_id: &str) -> Result<()> {
        // The robust, documented way to retrim free space on a volume is the
        // built-in optimizer: `defrag X: /L`. It requires elevation. This is a
        // best-effort step; failure is logged by the caller and is non-fatal.
        let drive = volume_id.trim_end_matches('\\'); // "C:\\" -> "C:"
        let output = std::process::Command::new("defrag")
            .arg(drive)
            .arg("/L")
            .output();
        match output {
            Ok(o) if o.status.success() => Ok(()),
            Ok(o) => Err(Error::platform(
                format!("defrag /L exited with {:?}", o.status.code()),
                o.status.code().map(|c| c as u32),
            )),
            Err(e) => Err(Error::Io(e)),
        }
    }
}

// ---------------------------------------------------------------------------
// Fill file
// ---------------------------------------------------------------------------

struct WindowsFillFile {
    handle: HANDLE,
    #[allow(dead_code)]
    direct: bool,
}

// The handle is used by exactly one worker thread at a time; ownership is moved
// into that thread. No shared mutation of the handle occurs.
unsafe impl Send for WindowsFillFile {}

impl FillFile for WindowsFillFile {
    fn write_block(&mut self, buf: &[u8]) -> Result<()> {
        if buf.is_empty() {
            return Ok(());
        }
        let mut written: u32 = 0;
        let ok = unsafe {
            WriteFile(
                self.handle,
                buf.as_ptr() as *const c_void,
                buf.len() as u32,
                &mut written,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            let code = unsafe { GetLastError() };
            if code == ERROR_DISK_FULL || code == ERROR_HANDLE_DISK_FULL {
                return Err(Error::DiskFull);
            }
            return Err(Error::platform("WriteFile", Some(code)));
        }
        if (written as usize) < buf.len() {
            // Wrote fewer bytes than requested with no error: the volume filled
            // mid-write. Treat as the normal terminal condition.
            return Err(Error::DiskFull);
        }
        Ok(())
    }

    fn sync(&mut self) -> Result<()> {
        let ok = unsafe { FlushFileBuffers(self.handle) };
        if ok == 0 {
            Err(Error::platform("FlushFileBuffers", Some(unsafe { GetLastError() })))
        } else {
            Ok(())
        }
    }
}

impl Drop for WindowsFillFile {
    fn drop(&mut self) {
        if self.handle != invalid_handle() {
            unsafe { CloseHandle(self.handle) };
        }
    }
}

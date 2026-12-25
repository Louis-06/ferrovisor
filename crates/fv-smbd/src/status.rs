//! Codes NTSTATUS utilisés par le serveur.

pub type Status = u32;

pub const SUCCESS: Status = 0;
pub const PENDING: Status = 0x0000_0103;
pub const NOTIFY_CLEANUP: Status = 0x0000_010B;
pub const NOTIFY_ENUM_DIR: Status = 0x0000_010C;
pub const BUFFER_OVERFLOW: Status = 0x8000_0005;
pub const NO_MORE_FILES: Status = 0x8000_0006;
pub const UNSUCCESSFUL: Status = 0xC000_0001;
pub const NOT_IMPLEMENTED: Status = 0xC000_0002;
pub const INVALID_INFO_CLASS: Status = 0xC000_0003;
pub const INFO_LENGTH_MISMATCH: Status = 0xC000_0004;
pub const INVALID_HANDLE: Status = 0xC000_0008;
pub const INVALID_PARAMETER: Status = 0xC000_000D;
pub const NO_SUCH_FILE: Status = 0xC000_000F;
pub const INVALID_DEVICE_REQUEST: Status = 0xC000_0010;
pub const END_OF_FILE: Status = 0xC000_0011;
pub const MORE_PROCESSING_REQUIRED: Status = 0xC000_0016;
pub const ACCESS_DENIED: Status = 0xC000_0022;
pub const BUFFER_TOO_SMALL: Status = 0xC000_0023;
pub const OBJECT_NAME_INVALID: Status = 0xC000_0033;
pub const OBJECT_NAME_NOT_FOUND: Status = 0xC000_0034;
pub const OBJECT_NAME_COLLISION: Status = 0xC000_0035;
pub const OBJECT_PATH_NOT_FOUND: Status = 0xC000_003A;
pub const SHARING_VIOLATION: Status = 0xC000_0043;
pub const FILE_LOCK_CONFLICT: Status = 0xC000_0054;
pub const LOCK_NOT_GRANTED: Status = 0xC000_0055;
pub const RANGE_NOT_LOCKED: Status = 0xC000_007E;
pub const INVALID_LOCK_RANGE: Status = 0xC000_01A1;
pub const LOGON_FAILURE: Status = 0xC000_006D;
pub const DISK_FULL: Status = 0xC000_007F;
pub const INSUFFICIENT_RESOURCES: Status = 0xC000_009A;
pub const FILE_IS_A_DIRECTORY: Status = 0xC000_00BA;
pub const NOT_SUPPORTED: Status = 0xC000_00BB;
pub const BAD_NETWORK_NAME: Status = 0xC000_00CC;
pub const NOT_SAME_DEVICE: Status = 0xC000_00D4;
pub const DIRECTORY_NOT_EMPTY: Status = 0xC000_0101;
pub const NOT_A_DIRECTORY: Status = 0xC000_0103;
pub const CANCELLED: Status = 0xC000_0120;
pub const CANNOT_DELETE: Status = 0xC000_0121;
pub const FILE_CLOSED: Status = 0xC000_0128;
pub const TOO_MANY_OPENED_FILES: Status = 0xC000_011F;
pub const IO_DEVICE_ERROR: Status = 0xC000_0185;
pub const FS_DRIVER_REQUIRED: Status = 0xC000_019C;
pub const USER_SESSION_DELETED: Status = 0xC000_0203;
pub const NOT_FOUND: Status = 0xC000_0225;
pub const NOT_A_REPARSE_POINT: Status = 0xC000_0275;
pub const NETWORK_NAME_DELETED: Status = 0xC000_00C9;
pub const NAME_TOO_LONG: Status = 0xC000_0106;
pub const MEDIA_WRITE_PROTECTED: Status = 0xC000_00A2;
pub const REQUEST_NOT_ACCEPTED: Status = 0xC000_00D0;
pub const INVALID_SMB: Status = 0x0001_0002;

/// Traduit un `errno` de macOS (`fv-fspass`) en NTSTATUS.
pub fn from_errno(e: i32) -> Status {
    match e {
        libc::ENOENT => OBJECT_NAME_NOT_FOUND,
        libc::ENOTDIR => NOT_A_DIRECTORY,
        libc::EEXIST => OBJECT_NAME_COLLISION,
        libc::EACCES | libc::EPERM | libc::EROFS => ACCESS_DENIED,
        libc::EISDIR => FILE_IS_A_DIRECTORY,
        libc::ENOTEMPTY => DIRECTORY_NOT_EMPTY,
        libc::ENOSPC | libc::EDQUOT | libc::EFBIG => DISK_FULL,
        libc::EMFILE | libc::ENFILE => TOO_MANY_OPENED_FILES,
        libc::ENAMETOOLONG => NAME_TOO_LONG,
        libc::EBUSY | libc::ETXTBSY => SHARING_VIOLATION,
        libc::EINVAL => INVALID_PARAMETER,
        libc::EXDEV => NOT_SAME_DEVICE,
        libc::ELOOP => OBJECT_NAME_NOT_FOUND,
        libc::EIO => IO_DEVICE_ERROR,
        _ => UNSUCCESSFUL,
    }
}

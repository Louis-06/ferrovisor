//! Modèle de configuration d'une VM Ferrovisor et gestion du bundle `.fvm` sur disque.

mod bundle;
mod config;
mod error;
mod host;

pub use bundle::{
    data_root, protected_roots, vms_root, CloneIdentityRequest, VmBundle, BUNDLE_EXTENSION,
};
pub use config::{
    convert_command, legacy_start_refusal, validate_name, validate_new_name, AutoSnapshots,
    BackendKind, DisplayConfig, DisplayFrontend, FirmwareConfig, GpuDriverTask, GpuMode,
    GuestLayout, GuestOs, KeyboardConfig, KeyboardMode, LinuxConfig, LinuxDesktop, LinuxDistro,
    LinuxShareBackend, LinuxSource, NetAdapter, NetworkConfig, NetworkMode, ResizeMode, Resolution,
    SharedFolder, SharingConfig, UsbConfig, UsbRule, VmConfig, WindowsShareBackend,
    COMMON_RESOLUTIONS, DEFAULT_CPUS, DEFAULT_DISK_GIB, DEFAULT_DRIVE_LETTER, DEFAULT_MEMORY_MIB,
    DEFAULT_NETWORK, DEFAULT_SHARE_NAME, DEFAULT_WINDOWS_BACKEND, DEFAULT_XHCI_PORTS,
    DESKTOP_MIN_DISK_GIB, DESKTOP_MIN_MEMORY_MIB, GUEST_SCALES, MAX_EXTRA_SCREENS, MAX_RESOLUTION,
    MAX_RESOLUTION_PIXELS, MAX_SHARED_FOLDERS, MAX_XHCI_PORTS, MIN_RESOLUTION,
};
pub use error::ConfigError;
pub use host::HostInfo;

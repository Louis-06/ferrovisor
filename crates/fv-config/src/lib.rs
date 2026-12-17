//! Modèle de configuration d'une VM Ferrovisor et gestion du bundle `.fvm` sur disque.

mod bundle;
mod config;
mod error;
mod host;

pub use bundle::{data_root, vms_root, VmBundle, BUNDLE_EXTENSION};
pub use config::{
    validate_name, BackendKind, DisplayConfig, DisplayFrontend, FirmwareConfig, GpuDriverTask,
    GpuMode, GuestLayout, GuestOs, KeyboardConfig, KeyboardMode, LinuxConfig, LinuxDistro,
    LinuxSource, NetAdapter, NetworkConfig, NetworkMode, ResizeMode, SharedFolder, SharingConfig,
    UsbConfig, UsbRule, VmConfig, DEFAULT_CPUS, DEFAULT_DISK_GIB, DEFAULT_DRIVE_LETTER,
    DEFAULT_MEMORY_MIB, DEFAULT_NETWORK, DEFAULT_SHARE_NAME, DEFAULT_XHCI_PORTS, MAX_XHCI_PORTS,
};
pub use error::ConfigError;
pub use host::HostInfo;

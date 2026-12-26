//! Périphériques émulés.

pub mod ahci;
pub mod fuse_server;
pub mod fwcfg;
pub mod ged;
mod gpu_blt;
pub mod hda;
pub mod nvme;
pub mod pflash;
mod pixels;
pub mod pl011;
pub mod pl031;
pub mod ramfb;
mod scanout;
pub mod tpm_crb;
pub mod virtio;
pub mod virtio_blk;
pub mod virtio_console;
pub mod virtio_fs;
pub mod virtio_gpu;
pub mod virtio_gpu3d;
pub mod virtio_gpu_gl;
pub mod virtio_input;
pub mod virtio_net;
pub mod virtio_rng;
pub mod xhci;

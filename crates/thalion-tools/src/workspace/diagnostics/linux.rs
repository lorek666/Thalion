use std::{fs, path::Path};

use cap_std::fs::Dir;
use nix::sys::{
    stat::{fstat, major, minor},
    statfs::{EXT4_SUPER_MAGIC, FsType, SYSFS_MAGIC, fstatfs},
    statvfs::FsFlags,
};
use thalion_core::diagnostics::DiagnosticError;

const XFS_SUPER_MAGIC: FsType = FsType(0x5846_5342);

pub(super) fn require_local_volume(dir: &Dir) -> Result<(), DiagnosticError> {
    let filesystem = fstatfs(dir).map_err(|_| DiagnosticError::InvalidDestination)?;
    if !matches!(
        filesystem.filesystem_type(),
        EXT4_SUPER_MAGIC | XFS_SUPER_MAGIC
    ) || filesystem.flags().contains(FsFlags::ST_RDONLY)
    {
        return Err(DiagnosticError::InvalidDestination);
    }

    let device = fstat(dir)
        .map_err(|_| DiagnosticError::InvalidDestination)?
        .st_dev;
    let sysfs =
        fs::File::open("/sys/dev/block").map_err(|_| DiagnosticError::InvalidDestination)?;
    if fstatfs(&sysfs)
        .map_err(|_| DiagnosticError::InvalidDestination)?
        .filesystem_type()
        != SYSFS_MAGIC
    {
        return Err(DiagnosticError::InvalidDestination);
    }
    let block = format!("/sys/dev/block/{}:{}", major(device), minor(device));
    let block = fs::canonicalize(block).map_err(|_| DiagnosticError::InvalidDestination)?;
    if direct_device_path(&block)
        && block
            .ancestors()
            .take_while(|path| path.starts_with("/sys/devices"))
            .any(has_local_driver)
    {
        Ok(())
    } else {
        Err(DiagnosticError::InvalidDestination)
    }
}

fn direct_device_path(block: &Path) -> bool {
    block.starts_with("/sys/devices")
        && !block.starts_with("/sys/devices/virtual")
        && !block.components().any(|component| {
            component.as_os_str().to_str().is_some_and(|name| {
                name.strip_prefix("session").is_some_and(|suffix| {
                    !suffix.is_empty() && suffix.bytes().all(|byte| byte.is_ascii_digit())
                })
            })
        })
}

fn has_local_driver(path: &Path) -> bool {
    fs::read_link(path.join("driver"))
        .ok()
        .and_then(|link| link.file_name().map(|name| name.to_owned()))
        .is_some_and(|name| {
            matches!(
                name.to_str(),
                Some(
                    "ahci"
                        | "nvme"
                        | "virtio_blk"
                        | "virtio_scsi"
                        | "hv_storvsc"
                        | "usb-storage"
                        | "uas"
                )
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requires_direct_block_topology() {
        for invalid in [
            "/var/tmp/devices/block/vda",
            "/sys/devices/virtual/block/loop0",
            "/sys/devices/virtual/block/dm-0",
            "/sys/devices/virtual/nvme-fabrics/ctl/nvme0/block/nvme0n1",
            "/sys/devices/pci/host0/session3/target0/block/sda/sda1",
        ] {
            assert!(!direct_device_path(Path::new(invalid)));
        }
        assert!(direct_device_path(Path::new(
            "/sys/devices/pci/virtio2/block/vda/vda1"
        )));
    }

    #[test]
    fn rejects_kernel_memory_filesystems_and_other_non_workspace_storage() {
        let directory = Dir::open_ambient_dir("/proc", cap_std::ambient_authority()).unwrap();
        assert_eq!(
            require_local_volume(&directory),
            Err(DiagnosticError::InvalidDestination)
        );
    }
}

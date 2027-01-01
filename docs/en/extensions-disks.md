# Disks

[Contents](README.md) · [Extensions](extensions.md) · [Network](extensions-network.md) · [Troubleshooting](troubleshooting.md) · [Magyarul](../hu/extensions-disks.md)

[Recovery](#recovery) · [Disk cloning](#disk-cloning)

Both are under **Tools, Disk**, in windows of their own, and both need administrator rights (root on Linux).

## Recovery

![Scan](../images/recovery-scan.png)

Deleted files, lost partitions, formatted drives. It only reads the disk, and what it finds cannot be saved back to the same one. If something important was deleted, stop using that drive first.

Pick the disk at the top, or open an image: `vhd` `vhdx` `vmdk` `vdi` `e01` `img` `dd` `raw` `bin` `ima`.

| Mode | |
| --- | --- |
| Quick scan | reads the records of the file system: names and folders of deleted files, in a short time |
| Deep scan | reads the whole area as well and recognises 178 kinds of files by their content; these have no names |

*Text fragments* searches for pieces of text you remember, separated by `;`.

Reads NTFS, FAT, exFAT, ext2/3/4, HFS+, APFS, XFS, Btrfs, squashfs and EROFS, also on LVM and on Windows dynamic disks. Not ReFS. Volumes encrypted with BitLocker or LUKS have to be unlocked beforehand.

![Results](../images/recovery-results.png)

The results are there while the scan is still running, with a preview. *Deleted* can usually be saved whole, *partly overwritten* will be damaged, *Overwritten* is gone.

**Partitions** shows the table of the disk and looks for lost ones. A found partition can be scanned like any other, or opened in the panel. If nothing was found but you know where it began, *Volume by hand* takes the numbers. The partition table is not written.

Failing disks: slow and unreadable stretches are left to the end, and the scan goes on later where it was stopped. What is read can go into an image file at the same time, and later scans can use that instead of the disk. The **Surface** tab reads the whole disk for errors, tries the bad areas again, and exports the map for `ddrescue`.

An SSD erases deleted blocks by itself (TRIM), often within seconds. From those nothing can be brought back.

## Disk cloning

![Layout](../images/clone-layout.png)

A whole disk or a single partition, onto another disk or into a `vhd`, `vhdx` or `vmdk` file, and back.

| Step | |
| --- | --- |
| Source | a disk, a partition, or a virtual disk |
| Target | everything on it is erased |
| Layout | what is copied, and who gets the space that remains |
| Summary | what will be lost; it starts after a tick |

*Used areas* skips the empty part, *Every sector* copies that too. *Read back the target* compares the finished copy with the source. A source that is larger than the target can be shrunk if it is NTFS, ext4 or Btrfs.

![Running](../images/clone-running.png)

With the window closed it goes on in the background. At the end the PC can sleep or shut down, and the report can be saved.

The disk the system runs from cannot be cloned. Start from another one for that. A stopped cloning cannot be continued, it has to be started over. Differencing disks and compressed `vmdk` files are not supported.

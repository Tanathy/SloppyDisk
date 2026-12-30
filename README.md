# Sloppy Disk

Sloppy Disk is a two-panel file manager for Windows and Linux. Not exactly lightweight, just runs well, packed with genuinely useful features. Written in Rust.

Still experimental. The UI toolkit is developed alongside it, so the look will keep changing.

Developed and vibed by Tanathy, with Roxxy and Claude.

## Features

* Copy and move on F5/F6, selection masks, quick filter, command line, tabs, hotlist.
* Background copy engine with verification, non-blocking conflict handling, retries, pause, speed limit and queue.
* Built-in terminal as a third column.
* Extensions for everything beyond file management (see below).
* Portable: all data lives in a `data/` folder next to the executable.
* Automatic updates, weekly unless set otherwise: only the packages whose hash changed are downloaded.
* Languages: English, Bulgarian, Croatian, Czech, Danish, Dutch, Finnish, French, German, Greek, Hungarian, Italian, Norwegian, Polish, Portuguese (also Brazilian), Romanian, Russian, Slovak, Slovenian, Spanish, Swedish, Turkish, Ukrainian.

## Gallery

![Two panels with marked files](screenshots/files.png)

| | |
| --- | --- |
| ![Thumbnails with quick view](screenshots/pictures.png)<br>Thumbnails and quick view | ![3D model in the quick view](screenshots/model.png)<br>3D models in the quick view |
| ![Terminal in the third column](screenshots/terminal.png)<br>Terminal | ![File operations window](screenshots/queue-dark.png)<br>File operations |
| ![Find files](screenshots/find.png)<br>Find files | ![Multi-rename](screenshots/multi-rename.png)<br>Multi-rename |

### Settings

| | |
| --- | --- |
| ![General settings](screenshots/preferences-general.png)<br>General | ![IO operations settings](screenshots/preferences-io.png)<br>IO operations with drive speed test |
| ![Extensions settings](screenshots/preferences-extensions.png)<br>Extensions | ![Column settings](screenshots/columns.png)<br>Columns |

### Extension views

| | |
| --- | --- |
| ![API tester](screenshots/api-tester.png)<br>API tester | ![HEX editor](screenshots/hex.png)<br>HEX editor |
| ![Remote connections](screenshots/connections.png)<br>Remote connections | ![Duplicate image finder](screenshots/duplicates.png)<br>Duplicate image finder |

## Extensions

| Extension | Description |
| --- | --- |
| Archives | zip, 7z, tar, gz, bz2, xz, zst: browse, extract, pack, modify |
| Remote connections | FTP, FTPS, SFTP, SCP, S3 and WebDAV in the panels |
| Phones (MTP) | Phones, cameras and players connected over MTP |
| Network | Computers and shares of the local network |
| Network scan | Devices of the local network with names, makers and services |
| Image viewer | F3 preview for images |
| 3D model viewer | 3D models in the quick view |
| HEX editor | Binary editor in the third column |
| Folder overview | Files of a folder and its subfolders by kind, in the quick view (Ctrl+Q) |
| Media player | Video and audio in the quick view (Ctrl+Q) |
| File metadata | EXIF, audio, video, document, program signature and rights fields as list columns, with search |
| Duplicate image finder | Copies of pictures at any size, quality or turn, look-alikes with the difference framed, cut-outs |
| Recovery | Deleted files and lost partitions |
| Disk cloning | Whole disks and partitions onto disks or into VHD, VHDX and VMDK files, and back |
| API tester, Sockets, WebSocket | HTTP and network testing |

## Download

**Windows** 10 or 11, 64-bit: [sloppydisk-win-x64.zip](releases/win-x64/sloppydisk-win-x64.zip). Unpack it anywhere, run `sloppydisk.exe`.

**Linux**, glibc 2.31 or newer (Ubuntu 20.04, Debian 11), X11 or Wayland:

| | x86-64 | ARM64 |
| --- | --- | --- |
| Portable, updates itself | [tar.gz](releases/linux-x64/sloppydisk-linux-x64.tar.gz) | [tar.gz](releases/linux-arm64/sloppydisk-linux-arm64.tar.gz) |
| Debian, Ubuntu | [deb](releases/linux-x64/sloppydisk_0.96c_amd64.deb) | [deb](releases/linux-arm64/sloppydisk_0.96c_arm64.deb) |

The portable one needs `curl`, OpenSSL (3 or 1.1.1) and `libxkbcommon`. Saved passwords need a master password on Linux, and files cannot be dragged out of the window there yet.

[Release notes](RELEASE_NOTES.md)

## Donation

If you liked the program and a feature or two was useful to you, consider buying me a coffee. It would mean a lot to me.

[<img src="source/src/icons/kofi.png" width="48" alt="Ko-fi">](https://ko-fi.com/tanathy)

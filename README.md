# Sloppy Disk

Sloppy Disk is a two-panel file manager for Windows, inspired by Total Commander. Not exactly lightweight, just runs well, packed with genuinely useful features. Written in Rust.

Still experimental. The UI toolkit is developed alongside it, so the look will keep changing.

Developed and vibed by Tanathy, with Roxxy and Claude.

## Features

* Total Commander key bindings: F5/F6 copy and move, selection masks, quick filter, command line, tabs, hotlist.
* Background copy engine with verification, non-blocking conflict handling, retries, pause, speed limit and queue.
* Built-in terminal as a third column.
* Extensions for everything beyond file management (see below).
* Portable: all data lives in a `data/` folder next to the executable.
* Automatic updates: only the packages whose hash changed are downloaded.
* Languages: English, Hungarian, German, French, Dutch, Slovak, Polish, Romanian.

## Extensions

| Extension | Description |
| --- | --- |
| Archives | zip, 7z, tar, gz, bz2, xz, zst: browse, extract, pack, modify |
| Remote connections | FTP, FTPS, SFTP, SCP, S3 and WebDAV in the panels |
| Phones (MTP) | Phones, cameras and players connected over MTP |
| Network | Computers and shares of the local network |
| Network scan | Devices of the local network with names, makers and services |
| Image viewer | F3 preview for images |
| HEX editor | Binary editor in the third column |
| Media player | Video and audio in the quick view (Ctrl+Q) |
| File metadata | EXIF, audio, video, document, program signature and rights fields as list columns, with search |
| Duplicate images | Duplicate and near-duplicate pictures |
| Recovery | Deleted files and lost partitions |
| API tester, Sockets, WebSocket | HTTP and network testing |

## Download

Download [sloppydisk-win-x64.zip](releases/win-x64/sloppydisk-win-x64.zip), unpack it anywhere and run `sloppydisk.exe`. Requires Windows 10 or 11, 64-bit.

## Donation

Sloppy Disk is free. If you find it useful, you can support its development on [Ko-fi](https://ko-fi.com/tanathy).
